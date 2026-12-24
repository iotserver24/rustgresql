use crate::executor::Executor;
use crate::parser;
use crate::storage::{new_db, Db};

/// One test database + executor shared across calls so DDL persists.
pub struct TestDb {
    pub db: Db,
    pub ex: Executor,
}

impl TestDb {
    pub fn new() -> Self {
        TestDb { db: new_db(), ex: Executor::new() }
    }
    pub fn exec(&mut self, sql: &str) -> Vec<String> {
        let mut tags = Vec::new();
        for stmt in parser::parse(sql).unwrap() {
            let r = self
                .ex
                .execute(&stmt, &self.db)
                .unwrap_or_else(|e| panic!("EXEC FAILED [{sql}]: {e}"));
            tags.push(format!("{} | {:?}", r.tag, r.rows));
        }
        tags
    }
}

#[test]
fn create_insert_select() {
    let mut td = TestDb::new();
    let tags = td.exec(
        "CREATE TABLE users (id int, name text); \
         INSERT INTO users VALUES (1, 'alice'), (2, 'bob'); \
         SELECT * FROM users;",
    );
    assert_eq!(tags[0], "CREATE TABLE | []");
    assert_eq!(tags[1], "INSERT 0 2 | []");
    assert_eq!(
        tags[2],
        "SELECT 2 | [[Some(\"1\"), Some(\"alice\")], [Some(\"2\"), Some(\"bob\")]]"
    );
}

#[test]
fn insert_with_column_list_and_coercion() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE t (a int, b text);");
    let tags = td.exec("INSERT INTO t (a, b) VALUES ('42', 7);");
    assert_eq!(tags[0], "INSERT 0 1 | []");
    let tags = td.exec("SELECT * FROM t;");
    assert!(tags[0].contains("Some(\"42\")"), "{:?}", tags[0]);
}

#[test]
fn where_and_operators() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE t (a int, b text);");
    td.exec("INSERT INTO t VALUES (1, 'x'), (2, 'y'), (3, 'z');");
    let tags = td.exec("SELECT b FROM t WHERE a >= 2 AND a < 4;");
    assert_eq!(tags[0], "SELECT 2 | [[Some(\"y\")], [Some(\"z\")]]");
    let tags = td.exec("SELECT b FROM t WHERE a = 2 OR b = 'x' ORDER BY a DESC;");
    assert_eq!(tags[0], "SELECT 2 | [[Some(\"y\")], [Some(\"x\")]]");
    let tags = td.exec("SELECT b FROM t WHERE a <> 2;");
    assert_eq!(tags[0], "SELECT 2 | [[Some(\"x\")], [Some(\"z\")]]");
}

#[test]
fn expressions_and_null() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE t (a int);");
    td.exec("INSERT INTO t VALUES (1), (2), (NULL);");
    let tags = td.exec("SELECT a + 10 FROM t WHERE a IS NOT NULL ORDER BY a DESC;");
    assert_eq!(tags[0], "SELECT 2 | [[Some(\"12\")], [Some(\"11\")]]");
    let tags = td.exec("SELECT a FROM t WHERE a IS NULL;");
    assert_eq!(tags[0], "SELECT 1 | [[None]]");
    let tags = td.exec("SELECT 1 + 2 * 3;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"7\")]]");
}

#[test]
fn update_delete() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE t (a int, b text);");
    td.exec("INSERT INTO t VALUES (1, 'x'), (2, 'y');");
    let tags = td.exec("UPDATE t SET b = 'zz' WHERE a = 1;");
    assert_eq!(tags[0], "UPDATE 1 | []");
    let tags = td.exec("SELECT b FROM t WHERE a = 1;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"zz\")]]");
    let tags = td.exec("DELETE FROM t WHERE a = 2;");
    assert_eq!(tags[0], "DELETE 1 | []");
    let tags = td.exec("SELECT a FROM t;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"1\")]]");
}

#[test]
fn mvcc_rollback_and_commit() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE t (a int);");
    td.exec("INSERT INTO t VALUES (1);");
    // rolled back insert should be invisible
    td.exec("BEGIN; INSERT INTO t VALUES (2); ROLLBACK;");
    let tags = td.exec("SELECT a FROM t;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"1\")]]");
    // committed insert should be visible
    td.exec("BEGIN; INSERT INTO t VALUES (3); COMMIT;");
    let tags = td.exec("SELECT a FROM t ORDER BY a;");
    assert_eq!(tags[0], "SELECT 2 | [[Some(\"1\")], [Some(\"3\")]]");
}

#[test]
fn similar_to_literal_dot() {
    let mut td = TestDb::new();
    let tags = td.exec(
        "SELECT 'abc' SIMILAR TO 'a%', 'abc' SIMILAR TO 'a_c', 'ab' SIMILAR TO 'a%', \
         'xyz' SIMILAR TO '%y%', 'a' SIMILAR TO 'b|a', 'abc' NOT SIMILAR TO 'x%', \
         'a.c' SIMILAR TO 'a.c', 'abc' SIMILAR TO 'a.*', NULL SIMILAR TO 'a';",
    );
    assert_eq!(
        tags[0],
        "SELECT 1 | [[Some(\"t\"), Some(\"t\"), Some(\"t\"), Some(\"t\"), Some(\"t\"), Some(\"t\"), Some(\"t\"), Some(\"f\"), None]]"
    );
    let tags = td.exec(
        "SELECT 'ab' SIMILAR TO '(a|b)%', 'ab' SIMILAR TO '(a|b)', \
         'aaa' SIMILAR TO '(a)*', '' SIMILAR TO '(a)*';",
    );
    assert_eq!(
        tags[0],
        "SELECT 1 | [[Some(\"t\"), Some(\"f\"), Some(\"t\"), Some(\"t\")]]"
    );
}

#[test]
fn snapshot_isolation_between_sessions() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE t (a int);");
    td.exec("INSERT INTO t VALUES (1);");

    // Session A opens a transaction; session B inserts (autocommit).
    let mut a = Executor::new();
    let begin = parser::parse("BEGIN;").unwrap();
    a.execute(&begin[0], &td.db).unwrap();
    let mut b = Executor::new();
    let ins = parser::parse("INSERT INTO t VALUES (9);").unwrap();
    b.execute(&ins[0], &td.db).unwrap();

    // A's snapshot was taken at BEGIN: B's new row invisible to A.
    let sel = parser::parse("SELECT a FROM t;").unwrap();
    let r = a.execute(&sel[0], &td.db).unwrap();
    assert_eq!(r.rows.len(), 1, "snapshot isolation: {:?}", r.rows);
    let r = b.execute(&sel[0], &td.db).unwrap();
    assert_eq!(r.rows.len(), 2, "other session sees both: {:?}", r.rows);
}

#[test]
fn limit_offset() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE t (a int);");
    td.exec("INSERT INTO t VALUES (1),(2),(3),(4),(5);");
    let tags = td.exec("SELECT a FROM t ORDER BY a LIMIT 2 OFFSET 1;");
    assert_eq!(tags[0], "SELECT 2 | [[Some(\"2\")], [Some(\"3\")]]");
}

#[test]
fn errors() {
    let mut td = TestDb::new();
    assert!(parser::parse("SELEC 1").is_err());
    let stmts = parser::parse("SELECT * FROM nope;").unwrap();
    assert!(td.ex.execute(&stmts[0], &td.db).is_err());
    let stmts = parser::parse("SELECT 1/0;").unwrap();
    assert!(td.ex.execute(&stmts[0], &td.db).is_err());
    let stmts = parser::parse("CREATE TABLE t (a int); CREATE TABLE t (a int);").unwrap();
    td.ex.execute(&stmts[0], &td.db).unwrap();
    assert!(td.ex.execute(&stmts[1], &td.db).is_err());
}

#[test]
fn drop_and_recreate() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE t (a int); INSERT INTO t VALUES (1);");
    td.exec("DROP TABLE t;");
    let tags = td.exec("CREATE TABLE t (b text); SELECT * FROM t;");
    assert_eq!(tags[0], "CREATE TABLE | []");
    assert_eq!(tags[1], "SELECT 0 | []");
}

#[test]
fn lexer_strings_and_comments() {
    use crate::lexer::tokenize;
    let t = tokenize("-- comment\nSELECT 'a''b' /* block */ FROM x;").unwrap();
    assert!(t.contains(&crate::lexer::Token::Str("a'b".into())));
    assert!(t.contains(&crate::lexer::Token::Ident("select".into())));
    assert!(t.contains(&crate::lexer::Token::Ident("from".into())));
}

#[test]
fn nested_block_comments() {
    use crate::lexer::tokenize;
    // Postgres nests block comments; stopping at the first */ leaves the
    // remainder of the inner comment as SQL and breaks the query.
    let t = tokenize("SELECT 1 /* outer /* inner */ still outer */ , 2;").unwrap();
    let idents: Vec<_> = t
        .iter()
        .filter(|t| matches!(t, crate::lexer::Token::Ident(_)))
        .collect();
    assert_eq!(idents.len(), 1, "only SELECT should survive the comments");
    // An unterminated block comment is an error, not a silent truncation.
    assert!(tokenize("SELECT 1 /* never closed").is_err());
}

#[test]
fn trailing_cast_is_applied() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE t (a int);");
    td.exec("INSERT INTO t VALUES (7);");
    // `a::text` followed by nothing used to drop the cast entirely, because
    // casts were only applied when another operator followed.
    let tags = td.exec("SELECT a::text FROM t;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"7\")]]");
    let tags = td.exec("SELECT a::bigint + 1 FROM t;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"8\")]]");
}

#[test]
fn catalog_types_parse() {
    // Regression suite and ORM catalog queries use oid/reg*/name heavily;
    // these used to be "unsupported type" parse errors.
    let mut td = TestDb::new();
    td.exec("CREATE TABLE c (oid int, relkind text);");
    td.exec("INSERT INTO c VALUES (1, 'r');");
    let stmts = parser::parse("SELECT oid::regclass, relkind::name FROM c;").unwrap();
    assert_eq!(td.ex.execute(&stmts[0], &td.db).map(|r| r.rows.len()).unwrap(), 1);
}


#[test]
fn show_params() {
    let mut td = TestDb::new();
    let tags = td.exec("SHOW server_version;");
    assert_eq!(tags[0], "SET | [[Some(\"18.0 (rustgres)\")]]");
}

#[test]
fn new_types_and_defaults() {
    let mut td = TestDb::new();
    td.exec(
        "CREATE TABLE events (id uuid DEFAULT gen_random_uuid(), \
         meta jsonb DEFAULT '{}'::jsonb, at timestamp with time zone DEFAULT now(), n int);",
    );
    let tags = td.exec("INSERT INTO events (n) VALUES (1);");
    assert_eq!(tags[0], "INSERT 0 1 | []");
    let tags = td.exec("SELECT id, meta, at FROM events;");
    assert!(tags[0].contains("Some(\"{}\")"), "{:?}", tags[0]);
    assert!(tags[0].contains("+00\""), "{:?}", tags[0]);
    let tags = td.exec("SELECT id FROM events;");
    let id = tags[0].split('"').nth(1).expect("uuid value");
    assert_eq!(id.len(), 36);
    assert!(id.chars().filter(|c| *c == '-').count() == 4);
}

#[test]
fn timestamptz_parsing() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE t (at timestamptz);");
    td.exec("INSERT INTO t VALUES ('2026-12-23 10:30:00+02'), ('2026-12-23T08:30:00Z');");
    let tags = td.exec("SELECT at FROM t ORDER BY at;");
    // both normalize to UTC 08:30
    assert_eq!(
        tags[0],
        "SELECT 2 | [[Some(\"2026-12-23 08:30:00.000+00\")], [Some(\"2026-12-23 08:30:00.000+00\")]]"
    );
}

#[test]
fn alter_table_add_column() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE t (a int);");
    td.exec("INSERT INTO t VALUES (1), (2);");
    let tags = td.exec("ALTER TABLE t ADD COLUMN b text DEFAULT 'x' NOT NULL;");
    assert_eq!(tags[0], "ALTER TABLE | []");
    let tags = td.exec("SELECT a, b FROM t ORDER BY a;");
    assert_eq!(
        tags[0],
        "SELECT 2 | [[Some(\"1\"), Some(\"x\")], [Some(\"2\"), Some(\"x\")]]"
    );
    td.exec("INSERT INTO t (a) VALUES (3);");
    let tags = td.exec("SELECT b FROM t WHERE a = 3;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"x\")]]");
}

#[test]
fn uuid_type_validation() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE t (id uuid);");
    td.exec("INSERT INTO t VALUES ('550e8400-e29b-41d4-a716-446655440000');");
    let tags = td.exec("SELECT id FROM t;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"550e8400-e29b-41d4-a716-446655440000\")]]");
    let stmts = parser::parse("INSERT INTO t VALUES ('nope');").unwrap();
    assert!(td.ex.execute(&stmts[0], &td.db).is_err());
}

#[test]
fn case_parse_probe() {
    // probe increasingly complex forms to find the exact failure
    for (i, sql) in [
        "SELECT CASE WHEN 1 <= 2 THEN 250 ELSE 9 END;",
        "SELECT CASE WHEN p <= 2 THEN 250 END FROM s;",
        "SELECT CASE WHEN p <= 2 THEN 250 WHEN p <= 5 THEN 350 END FROM s;",
        "SELECT CASE WHEN p <= 2 THEN 250 ELSE LEAST(p, 9) END FROM s;",
        "SELECT CASE WHEN p <= 2 THEN 250 ELSE LEAST(GREATEST(p * 3, 1200), 2500) END FROM s;",
    ].iter().enumerate() {
        match parser::parse(sql) {
            Ok(_) => println!("probe {} OK", i),
            Err(e) => println!("probe {} FAIL: {}", i, e),
        }
    }
}

#[test]
fn case_execution_updates() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE s (p int, a bool);");
    td.exec("INSERT INTO s VALUES (10, true), (200, true), (400, false);");
    let tags = td.exec(
        "UPDATE s SET p = CASE WHEN p <= 15 THEN 250 WHEN p <= 50 THEN 350 WHEN p <= 120 THEN 500 WHEN p <= 300 THEN 800 ELSE LEAST(GREATEST(p * 3, 1200), 2500) END WHERE a = true;",
    );
    assert_eq!(tags[0], "UPDATE 2 | []");
    let r = td.exec("SELECT p FROM s ORDER BY p;");
    // 10 -> 250 (p <= 15), 200 -> 800 (p <= 300), 400 untouched
    assert_eq!(r[0], "SELECT 3 | [[Some(\"250\")], [Some(\"400\")], [Some(\"800\")]]");
}

#[test]
fn group_by_having_aggregates() {
    let mut td = TestDb::new();
    td.exec(
        "CREATE TABLE sales (region text, amount int); \
         INSERT INTO sales VALUES ('east', 10), ('east', 20), ('west', 5), ('west', 15), ('north', 1);",
    );
    let tags = td.exec("SELECT region, count(*), sum(amount) FROM sales GROUP BY region ORDER BY region;");
    assert_eq!(
        tags[0],
        "SELECT 3 | [[Some(\"east\"), Some(\"2\"), Some(\"30\")], [Some(\"north\"), Some(\"1\"), Some(\"1\")], [Some(\"west\"), Some(\"2\"), Some(\"20\")]]"
    );
    let tags = td.exec("SELECT region, avg(amount) FROM sales GROUP BY region HAVING sum(amount) > 10 ORDER BY region;");
    // PostgreSQL returns numeric for avg(), which prints 16 decimal places
    // for integer input (verified against PostgreSQL 18).
    assert_eq!(
        tags[0],
        "SELECT 2 | [[Some(\"east\"), Some(\"15.0000000000000000\")], [Some(\"west\"), Some(\"10.0000000000000000\")]]"
    );
    // global aggregate without GROUP BY
    let tags = td.exec("SELECT count(*), min(amount), max(amount) FROM sales WHERE amount > 4;");
    assert_eq!(tags[0], "SELECT 3 | [[Some(\"4\"), Some(\"5\"), Some(\"20\")]]");
}

#[test]
fn joins_inner_and_left() {
    let mut td = TestDb::new();
    td.exec(
        "CREATE TABLE dept (id int, name text); \
         CREATE TABLE emp (name text, dept_id int, salary int); \
         INSERT INTO dept VALUES (1, 'eng'), (2, 'sales'), (3, 'hr'); \
         INSERT INTO emp VALUES ('a', 1, 100), ('b', 2, 200), ('c', 9, 300);",
    );
    // inner join
    let tags = td.exec("SELECT emp.name, dept.name FROM emp JOIN dept ON emp.dept_id = dept.id ORDER BY emp.name;");
    assert_eq!(
        tags[0],
        "SELECT 2 | [[Some(\"a\"), Some(\"eng\")], [Some(\"b\"), Some(\"sales\")]]"
    );
    // left join: 'c' kept with NULL dept
    let tags = td.exec("SELECT emp.name, dept.name FROM emp LEFT JOIN dept ON emp.dept_id = dept.id ORDER BY emp.name;");
    assert_eq!(
        tags[0],
        "SELECT 3 | [[Some(\"a\"), Some(\"eng\")], [Some(\"b\"), Some(\"sales\")], [Some(\"c\"), None]]"
    );
    // join + group by across tables
    let tags = td.exec("SELECT dept.name, count(*), sum(emp.salary) FROM emp JOIN dept ON emp.dept_id = dept.id GROUP BY dept.name ORDER BY dept.name;");
    assert_eq!(
        tags[0],
        "SELECT 2 | [[Some(\"eng\"), Some(\"1\"), Some(\"100\")], [Some(\"sales\"), Some(\"1\"), Some(\"200\")]]"
    );
}

#[test]
fn unique_index_enforced_on_insert() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE u (id int);");
    td.exec("CREATE UNIQUE INDEX u_id_idx ON u (id);");
    td.exec("INSERT INTO u VALUES (1);");
    // duplicate insert must fail with the PG-style error
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        td.exec("INSERT INTO u VALUES (1);")
    }));
    assert!(result.is_err(), "duplicate insert should violate unique constraint");
    // non-duplicate still works, index maintained
    td.exec("INSERT INTO u VALUES (2);");
    let tags = td.exec("SELECT id FROM u WHERE id = 2;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"2\")]]");
}


#[test]
fn union_and_derived_tables() {
    let mut td = TestDb::new();
    // UNION ALL appends; UNION dedups
    let tags = td.exec("SELECT 1 AS x UNION ALL SELECT 1 UNION ALL SELECT 2;");
    assert_eq!(tags[0], "SELECT 3 | [[Some(\"1\")], [Some(\"1\")], [Some(\"2\")]]");
    let tags = td.exec("SELECT 1 AS x UNION SELECT 1 UNION SELECT 2;");
    assert_eq!(tags[0], "SELECT 2 | [[Some(\"1\")], [Some(\"2\")]]");
    // derived table + group by
    td.exec("CREATE TABLE t (region text, amount int);");
    td.exec("INSERT INTO t VALUES ('e', 10), ('e', 20), ('w', 5);");
    let tags = td.exec("SELECT region, sum(amount) FROM (SELECT region, amount FROM t WHERE amount > 4) s GROUP BY region ORDER BY region;");
    assert_eq!(tags[0], "SELECT 2 | [[Some(\"e\"), Some(\"30\")], [Some(\"w\"), Some(\"5\")]]");
    // derived table with UNION ALL inside (the Anisurge/Drizzle pattern)
    let tags = td.exec("SELECT region, count(*) FROM (SELECT 'e' AS region, 10 AS amount UNION ALL SELECT 'e', 20 UNION ALL SELECT 'w', 5) s GROUP BY region ORDER BY region;");
    assert_eq!(tags[0], "SELECT 2 | [[Some(\"e\"), Some(\"2\")], [Some(\"w\"), Some(\"1\")]]");
}



#[test]
fn views_expand_over_live_data() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE acct (id int, bal int);");
    td.exec("INSERT INTO acct VALUES (1, 100), (2, 50);");
    td.exec("CREATE VIEW rich AS SELECT id, bal FROM acct WHERE bal > 60;");
    // The view reads current rows, not a snapshot taken at CREATE time.
    let tags = td.exec("SELECT * FROM rich;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"1\"), Some(\"100\")]]");
    td.exec("INSERT INTO acct VALUES (3, 900);");
    let tags = td.exec("SELECT id FROM rich ORDER BY id;");
    assert_eq!(tags[0], "SELECT 2 | [[Some(\"1\")], [Some(\"3\")]]");
    // Views compose with filters, aggregates, and aliases.
    let tags = td.exec("SELECT count(*) FROM rich;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"2\")]]");
    td.exec("DROP VIEW rich;");
    let gone = parser::parse("SELECT * FROM rich;").unwrap();
    assert!(
        td.ex.execute(&gone[0], &td.db).is_err(),
        "a dropped view must no longer resolve"
    );
}

#[test]
fn triggers_run_on_insert() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE users (id int, username text);");
    td.exec("CREATE TABLE profiles (user_id int, name text);");
    // The pattern from a real migration: create a row in a second table on
    // every insert, reading NEW from the firing row.
    td.exec("CREATE FUNCTION mk_profile() RETURNS trigger LANGUAGE plpgsql AS $$\nBEGIN\n  INSERT INTO profiles (user_id, name) VALUES (NEW.id, NEW.username);\n  RETURN NEW;\nEND;\n$$;");
    td.exec("CREATE TRIGGER users_mk_profile AFTER INSERT ON users FOR EACH ROW EXECUTE FUNCTION mk_profile();");
    td.exec("INSERT INTO users VALUES (7, 'ada');");
    let tags = td.exec("SELECT user_id, name FROM profiles;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"7\"), Some(\"ada\")]]");
    // Fires once per inserted row, not once per statement.
    td.exec("INSERT INTO users VALUES (8, 'bob'), (9, 'cy');");
    let tags = td.exec("SELECT count(*) FROM profiles;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"3\")]]");
}

#[test]
fn unsupported_ddl_errors_instead_of_silently_passing() {
    let mut td = TestDb::new();
    // These used to parse as no-ops, so a migration looked successful while
    // the object was never installed. They must report an error.
    for sql in [
        "CREATE EXTENSION IF NOT EXISTS pgcrypto;",
        "CREATE POLICY p ON t USING (true);",
    ] {
        let stmt = parser::parse(sql);
        let outcome = stmt.and_then(|s| td.ex.execute(&s[0], &td.db));
        assert!(outcome.is_err(), "expected an error for: {sql}");
    }
    // CREATE TYPE is implemented now, so it must succeed and be usable
    // rather than merely being accepted.
    td.exec("CREATE TYPE mood AS ENUM ('a','b');");
    td.exec("CREATE TABLE tm (m mood);");
    td.exec("INSERT INTO tm VALUES ('a');");
    let tags = td.exec("SELECT m FROM tm;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"a\")]]");
}

#[test]
fn do_block_executes_inline() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE t (v int);");
    let tags = td.exec("DO $$ INSERT INTO t VALUES (1); INSERT INTO t VALUES (2); $$;");
    assert_eq!(tags[0], "DO | []");
    // The block's statements really ran.
    let tags = td.exec("SELECT count(*) FROM t;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"2\")]]");
}

#[test]
fn composite_index_lookup_and_unique() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE w (user_id int, anime_id int, note text);");
    td.exec("CREATE UNIQUE INDEX w_uk ON w (user_id, anime_id);");
    td.exec("INSERT INTO w VALUES (1, 10, 'a'), (1, 20, 'b'), (2, 10, 'c');");
    // same (user_id, anime_id) pair must be rejected (unique violation panics
    // the exec helper — same assertion style as unique_index_enforced_on_insert)
    let dup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        td.exec("INSERT INTO w VALUES (1, 10, 'x');")
    }));
    assert!(dup.is_err(), "duplicate pair must violate the unique constraint");
    // the table still has 3 rows (insert was rejected)
    let tags = td.exec("SELECT count(*) FROM w;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"3\")]]");
    // different pair with same first column is fine
    td.exec("INSERT INTO w VALUES (1, 30, 'd');");
    // index scan on the composite key
    let tags = td.exec("SELECT note FROM w WHERE user_id = 2 AND anime_id = 10;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"c\")]]");
    // index still maintained after delete + insert
    td.exec("DELETE FROM w WHERE user_id = 1 AND anime_id = 20;");
    td.exec("INSERT INTO w VALUES (1, 20, 'b2');");
    let tags = td.exec("SELECT count(*) FROM w WHERE user_id = 1;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"3\")]]");
}

#[test]
fn idempotent_ddl_guards_are_honored() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE u (id int, name text);");
    // The exact pattern migration tools emit: apply only when the catalog
    // says the constraint is absent (previously the whole guard was dropped).
    let ddl = "DO $$ BEGIN\n  IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'u_id_uniq') THEN\n    ALTER TABLE u ADD CONSTRAINT u_id_uniq UNIQUE (id);\n  END IF;\nEND $$;";
    td.exec(ddl);
    let tags = td.exec("SELECT conname FROM pg_constraint WHERE conname = 'u_id_uniq';");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"u_id_uniq\")]]");
    // Re-running must not error and must not duplicate the constraint.
    td.exec(ddl);
    // The constraint is actually ENFORCED, not just recorded.
    td.exec("INSERT INTO u VALUES (1, 'a');");
    let dup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        td.exec("INSERT INTO u VALUES (1, 'b');")
    }));
    assert!(dup.is_err(), "the guarded constraint must reject duplicates");
}

#[test]
fn exception_handlers_make_ddl_rerunnable() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE s (id int, code text);");
    let ddl = "DO $$ BEGIN\n  ALTER TABLE s ADD CONSTRAINT s_code_uniq UNIQUE (code);\nEXCEPTION\n  WHEN duplicate_object THEN null;\nEND $$;";
    td.exec(ddl);
    // The second run hits "already exists" and the handler swallows it.
    td.exec(ddl);
    let tags = td.exec("SELECT count(*) FROM pg_constraint WHERE conname = 's_code_uniq';");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"1\")]]");
}

#[test]
fn alter_table_applies_every_action() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE m (id int);");
    // A multi-action ALTER TABLE must add all three columns, not just the
    // first (keeping one silently lost columns later statements need).
    td.exec("ALTER TABLE m ADD COLUMN IF NOT EXISTS a text DEFAULT 'x', ADD COLUMN IF NOT EXISTS b text DEFAULT 'y', ADD COLUMN IF NOT EXISTS c int DEFAULT 7;");
    td.exec("INSERT INTO m (id) VALUES (1);");
    let tags = td.exec("SELECT a, b, c FROM m;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"x\"), Some(\"y\"), Some(\"7\")]]");
    // Widen a column type; existing values are preserved.
    td.exec("ALTER TABLE m ALTER COLUMN c SET DATA TYPE bigint;");
    let tags = td.exec("SELECT c FROM m;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"7\")]]");
    // DROP COLUMN removes the data too.
    td.exec("ALTER TABLE m DROP COLUMN b;");
    let tags = td.exec("SELECT count(*) FROM m;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"1\")]]");
}

#[test]
fn update_enforces_unique_constraint() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE u (id int, code text);");
    td.exec("ALTER TABLE u ADD CONSTRAINT u_code_uniq UNIQUE (code);");
    td.exec("INSERT INTO u VALUES (1, 'aa'), (2, 'bb');");
    // Colliding update must be rejected and leave the row untouched.
    let bad = parser::parse("UPDATE u SET code = 'bb' WHERE id = 1;").unwrap();
    assert!(td.ex.execute(&bad[0], &td.db).is_err());
    let tags = td.exec("SELECT code FROM u WHERE id = 1;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"aa\")]]");
    // Non-colliding update succeeds.
    td.exec("UPDATE u SET code = 'cc' WHERE id = 1;");
    let tags = td.exec("SELECT code FROM u WHERE id = 1;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"cc\")]]");
    // Updating a row to its own value is not a self-collision.
    td.exec("UPDATE u SET code = 'cc' WHERE id = 1;");
}

#[test]
fn update_enforces_foreign_key() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE p (id int);");
    td.exec("CREATE TABLE c (id int, pid int);");
    td.exec("ALTER TABLE c ADD CONSTRAINT c_p_fk FOREIGN KEY (pid) REFERENCES p (id);");
    td.exec("INSERT INTO p VALUES (1), (2);");
    td.exec("INSERT INTO c VALUES (10, 1);");
    // Pointing at a missing parent must fail.
    let bad = parser::parse("UPDATE c SET pid = 99 WHERE id = 10;").unwrap();
    assert!(td.ex.execute(&bad[0], &td.db).is_err());
    // Moving to an existing parent succeeds.
    td.exec("UPDATE c SET pid = 2 WHERE id = 10;");
    let tags = td.exec("SELECT pid FROM c WHERE id = 10;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"2\")]]");
}

#[test]
fn referential_actions_on_delete() {
    let mut td = TestDb::new();
    // NO ACTION: deleting a referenced parent is rejected.
    td.exec("CREATE TABLE p1 (id int);");
    td.exec("CREATE TABLE c1 (id int, pid int REFERENCES p1(id));");
    td.exec("INSERT INTO p1 VALUES (1);");
    td.exec("INSERT INTO c1 VALUES (10, 1);");
    let bad = parser::parse("DELETE FROM p1 WHERE id = 1;").unwrap();
    assert!(td.ex.execute(&bad[0], &td.db).is_err());

    // CASCADE: children go with the parent.
    td.exec("CREATE TABLE p2 (id int);");
    td.exec("CREATE TABLE c2 (id int, pid int REFERENCES p2(id) ON DELETE CASCADE);");
    td.exec("INSERT INTO p2 VALUES (1), (2);");
    td.exec("INSERT INTO c2 VALUES (10, 1), (11, 1), (12, 2);");
    td.exec("DELETE FROM p2 WHERE id = 1;");
    let tags = td.exec("SELECT count(*) FROM c2;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"1\")]]");

    // SET NULL: children survive with a null reference.
    td.exec("CREATE TABLE p3 (id int);");
    td.exec("CREATE TABLE c3 (id int, pid int REFERENCES p3(id) ON DELETE SET NULL);");
    td.exec("INSERT INTO p3 VALUES (1);");
    td.exec("INSERT INTO c3 VALUES (10, 1);");
    td.exec("DELETE FROM p3 WHERE id = 1;");
    let tags = td.exec("SELECT pid IS NULL FROM c3;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"t\")]]");
}

#[test]
fn inline_create_table_constraints_are_enforced() {
    let mut td = TestDb::new();
    // Column-level REFERENCES used to be parsed and silently dropped, so the
    // integrity rule never existed.
    td.exec("CREATE TABLE p (id int);");
    td.exec("CREATE TABLE c (id int, pid int REFERENCES p(id));");
    td.exec("INSERT INTO p VALUES (1);");
    let bad = parser::parse("INSERT INTO c VALUES (10, 99);").unwrap();
    assert!(
        td.ex.execute(&bad[0], &td.db).is_err(),
        "inline REFERENCES must be enforced"
    );
    // A dangling reference is rejected at CREATE time.
    let dangling = parser::parse("CREATE TABLE d (x int REFERENCES nonexistent(id));").unwrap();
    assert!(td.ex.execute(&dangling[0], &td.db).is_err());
}

#[test]
fn error_aborts_explicit_transaction() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE ta (id int UNIQUE);");
    td.exec("BEGIN;");
    td.exec("INSERT INTO ta VALUES (1);");
    // The duplicate fails and poisons the transaction.
    let dup = parser::parse("INSERT INTO ta VALUES (1);").unwrap();
    assert!(td.ex.execute(&dup[0], &td.db).is_err());
    // Postgres refuses further statements in an aborted transaction.
    let more = parser::parse("INSERT INTO ta VALUES (2);").unwrap();
    let err = match td.ex.execute(&more[0], &td.db) {
        Err(e) => e,
        Ok(_) => panic!("statement in an aborted transaction must be refused"),
    };
    assert!(err.contains("aborted"), "got: {err}");
    // COMMIT of an aborted transaction rolls back instead of committing.
    td.exec("COMMIT;");
    let tags = td.exec("SELECT count(*) FROM ta;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"0\")]]");
}

#[test]
fn update_from_uses_the_from_table_values() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE uf1 (id int, val int);");
    td.exec("CREATE TABLE uf2 (id int, bonus int);");
    td.exec("INSERT INTO uf1 VALUES (1, 10), (2, 20);");
    td.exec("INSERT INTO uf2 VALUES (1, 5), (2, 6);");
    // Qualified columns must resolve to the FROM table, not fall back to the
    // target's same-named column (which produced 25 instead of 26).
    td.exec("UPDATE uf1 SET val = uf1.val + uf2.bonus FROM uf2 WHERE uf1.id = uf2.id;");
    let tags = td.exec("SELECT id, val FROM uf1 ORDER BY id;");
    assert_eq!(tags[0], "SELECT 2 | [[Some(\"1\"), Some(\"15\")], [Some(\"2\"), Some(\"26\")]]");
}

#[test]
fn check_constraints_are_enforced() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE ck (id int, age int CONSTRAINT ck_age CHECK (age >= 0));");
    td.exec("INSERT INTO ck VALUES (1, 5);");
    let bad = parser::parse("INSERT INTO ck VALUES (2, -1);").unwrap();
    assert!(td.ex.execute(&bad[0], &td.db).is_err(), "CHECK must reject -1");
    // An update into violation is rejected too.
    td.exec("INSERT INTO ck VALUES (2, 9);");
    let bad_upd = parser::parse("UPDATE ck SET age = -5 WHERE id = 2;").unwrap();
    assert!(td.ex.execute(&bad_upd[0], &td.db).is_err());
}

#[test]
fn drop_table_unregisters_its_constraints() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE dp (id int);");
    td.exec("CREATE TABLE dc (id int, pid int, CONSTRAINT dc_fk FOREIGN KEY (pid) REFERENCES dp (id));");
    // Dropping and recreating the child must be able to reuse the name
    // (migration 0059 does exactly this).
    td.exec("DROP TABLE dc CASCADE;");
    td.exec("CREATE TABLE dc (id int, pid int, CONSTRAINT dc_fk FOREIGN KEY (pid) REFERENCES dp (id));");
    td.exec("INSERT INTO dp VALUES (1);");
    td.exec("INSERT INTO dc VALUES (10, 1);");
    let bad = parser::parse("INSERT INTO dc VALUES (11, 99);").unwrap();
    assert!(td.ex.execute(&bad[0], &td.db).is_err());
}

#[test]
fn scalar_functions_and_operators() {
    let mut td = TestDb::new();
    // Bare zero-arg calls used to fail with "misplaced *".
    let tags = td.exec("SELECT now() IS NOT NULL;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"t\")]]");
    // md5 is core PostgreSQL, not an extension.
    let tags = td.exec("SELECT md5('abc');");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"900150983cd24fb0d6963f7d28e17f72\")]]");
    let tags = td.exec("SELECT md5('');");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"d41d8cd98f00b204e9800998ecf8427e\")]]");
    // Exponentiation operator.
    let tags = td.exec("SELECT 2 ^ 10;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"1024\")]]");
    // SQL-standard substring syntax.
    let tags = td.exec("SELECT substring('abcdef' from 2 for 3);");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"bcd\")]]");
    let tags = td.exec("SELECT substring('abcdef' from 3);");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"cdef\")]]");
    let tags = td.exec("SELECT initcap('hello world');");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"Hello World\")]]");
}

#[test]
fn numeric_is_exact_not_float() {
    let mut td = TestDb::new();
    // The classic float error must not appear: numeric is an exact decimal.
    let tags = td.exec("SELECT 0.1::numeric + 0.2::numeric;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"0.3\")]]");
    // Money-style multiplication stays exact.
    let tags = td.exec("SELECT 1.005::numeric * 3;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"3.015\")]]");
    // Values beyond f64's 15-16 significant digits survive.
    let tags = td.exec("SELECT 1234567890123456789.55 * 2;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"2469135780246913579.10\")]]");
    // PostgreSQL's division scale rule.
    let tags = td.exec("SELECT 10.00::numeric / 4;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"2.5000000000000000\")]]");
    let tags = td.exec("SELECT 1::numeric / 3;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"0.33333333333333333333\")]]");
    let tags = td.exec("SELECT 1.5::numeric / 2.5;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"0.60000000000000000000\")]]");
    // Equal values with different scale are equal.
    let tags = td.exec("SELECT 1.0::numeric = 1.00::numeric;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"t\")]]");
    // Division by zero is an error, not infinity.
    let bad = parser::parse("SELECT 1::numeric / 0;").unwrap();
    assert!(td.ex.execute(&bad[0], &td.db).is_err());
}

#[test]
fn numeric_column_stores_exactly() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE money (id int, amount numeric);");
    td.exec("INSERT INTO money VALUES (1, 19.99), (2, 0.01), (3, 1234567890123456789.55);");
    let tags = td.exec("SELECT amount FROM money ORDER BY id;");
    assert_eq!(
        tags[0],
        "SELECT 3 | [[Some(\"19.99\")], [Some(\"0.01\")], [Some(\"1234567890123456789.55\")]]"
    );
    // Summing money must not drift. The expected value is PostgreSQL 18's
    // own answer for these inputs.
    let tags = td.exec("SELECT sum(amount) FROM money;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"1234567890123456809.55\")]]");
}

#[test]
fn correlated_subqueries_see_the_outer_row() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE cq (id int, v int);");
    td.exec("INSERT INTO cq VALUES (1, 10), (2, 20), (3, 30);");
    // The subquery's predicate refers to the outer row, so each row gets its
    // own answer.
    let tags = td.exec("SELECT id FROM cq WHERE NOT EXISTS (SELECT 1 FROM cq x WHERE x.v > 25 AND x.id = cq.id) ORDER BY id;");
    assert_eq!(tags[0], "SELECT 2 | [[Some(\"1\")], [Some(\"2\")]]");
    let tags = td.exec("SELECT id FROM cq WHERE EXISTS (SELECT 1 FROM cq x WHERE x.v > 25 AND x.id = cq.id);");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"3\")]]");
    // Correlated scalar subquery.
    let tags = td.exec("SELECT id, (SELECT count(*) FROM cq y WHERE y.v <= cq.v) FROM cq ORDER BY id;");
    assert_eq!(
        tags[0],
        "SELECT 3 | [[Some(\"1\"), Some(\"1\")], [Some(\"2\"), Some(\"2\")], [Some(\"3\"), Some(\"3\")]]"
    );
}

#[test]
fn distinct_and_distinct_aggregates() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE dg (g text, v int);");
    td.exec("INSERT INTO dg VALUES ('a', 1), ('a', 2), ('b', 5), ('c', 1);");
    let tags = td.exec("SELECT DISTINCT v FROM dg ORDER BY v;");
    assert_eq!(tags[0], "SELECT 3 | [[Some(\"1\")], [Some(\"2\")], [Some(\"5\")]]");
    let tags = td.exec("SELECT count(DISTINCT v) FROM dg;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"3\")]]");
    let tags = td.exec("SELECT sum(DISTINCT v), avg(DISTINCT v) FROM dg;");
    assert_eq!(
        tags[0],
        // PostgreSQL's numeric division scale for 8/3 is 16 places.
        "SELECT 2 | [[Some(\"8\"), Some(\"2.6666666666666667\")]]"
    );
}

#[test]
fn aggregate_over_empty_table_yields_null() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE et (v int);");
    let tags = td.exec("SELECT count(*), sum(v), avg(v), min(v), max(v) FROM et;");
    assert_eq!(
        tags[0],
        "SELECT 5 | [[Some(\"0\"), None, None, None, None]]"
    );
}

#[test]
fn scalar_functions_match_postgres() {
    let mut td = TestDb::new();
    let tags = td.exec("SELECT repeat('ab', 3), replace('aXb', 'X', '-'), split_part('a,b,c', ',', 2);");
    assert_eq!(
        tags[0],
        "SELECT 1 | [[Some(\"ababab\"), Some(\"a-b\"), Some(\"b\")]]"
    );
    let tags = td.exec("SELECT mod(10, 3), sqrt(16), trunc(1.9);");
    // The tag counts result rows, not columns.
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"1\"), Some(\"4\"), Some(\"1\")]]");
    // Prefix NOT is not a function call.
    let tags = td.exec("SELECT NOT (1 = 2);");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"t\")]]");
    let tags = td.exec("SELECT NOT (1 = 1);");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"f\")]]");
}

#[test]
fn window_functions_project_the_right_column_count() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE wq (g text, v int);");
    td.exec("INSERT INTO wq VALUES ('a', 1), ('a', 2), ('b', 3);");
    let tags = td.exec("SELECT g, v, row_number() OVER (PARTITION BY g ORDER BY v) FROM wq ORDER BY g, v;");
    assert_eq!(
        tags[0],
        "SELECT 3 | [[Some(\"a\"), Some(\"1\"), Some(\"1\")], [Some(\"a\"), Some(\"2\"), Some(\"2\")], [Some(\"b\"), Some(\"3\"), Some(\"1\")]]"
    );
}

#[test]
fn unknown_column_errors_even_on_an_empty_table() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE ec (v int);");
    // Per-row evaluation would never run on an empty table, which used to make
    // this silently succeed. PostgreSQL reports it at plan time.
    let stmts = crate::parser::parse("SELECT nope FROM ec;").unwrap();
    let err = match td.ex.execute(&stmts[0], &td.db) {
        Ok(_) => panic!("expected an error for an unknown column"),
        Err(e) => e,
    };
    assert!(err.contains("does not exist"), "unexpected message: {err}");
    // A valid column still works.
    let tags = td.exec("SELECT v FROM ec;");
    assert_eq!(tags[0], "SELECT 0 | []");
}

#[test]
fn introspection_catalogs_answer_like_postgres() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE intro (id int NOT NULL, name text);");
    // pg_class joined to pg_namespace, schema-qualified, as ORM tools do.
    let tags = td.exec(
        "SELECT c.relname FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind = 'r' AND n.nspname = 'public' ORDER BY c.relname;",
    );
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"intro\")]]");
    // information_schema.columns with type and nullability.
    let tags = td.exec(
        "SELECT column_name, data_type, is_nullable FROM information_schema.columns WHERE table_name = 'intro' ORDER BY ordinal_position;",
    );
    assert_eq!(
        tags[0],
        "SELECT 2 | [[Some(\"id\"), Some(\"integer\"), Some(\"NO\")], [Some(\"name\"), Some(\"text\"), Some(\"YES\")]]"
    );
    // pg_tables.
    let tags = td.exec("SELECT tablename FROM pg_catalog.pg_tables WHERE schemaname = 'public' ORDER BY tablename;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"intro\")]]");
}

#[test]
fn arrays_store_and_query_like_postgres() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE ar (id int, tags int[]);");
    td.exec("INSERT INTO ar VALUES (1, '{10,20,30}'), (2, '{5}');");
    // Text output format matches PostgreSQL.
    let tags = td.exec("SELECT tags FROM ar ORDER BY id;");
    assert_eq!(tags[0], "SELECT 2 | [[Some(\"{10,20,30}\")], [Some(\"{5}\")]]");
    // Subscripts are 1-based; out of range is NULL.
    let tags = td.exec("SELECT tags[1], tags[2], tags[9] FROM ar WHERE id = 1;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"10\"), Some(\"20\"), None]]");
    // Length and cardinality.
    let tags = td.exec("SELECT array_length(tags, 1), cardinality(tags) FROM ar WHERE id = 1;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"3\"), Some(\"3\")]]");
    // ARRAY constructor and quantified comparison.
    let tags = td.exec("SELECT ARRAY[1, 2, 3];");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"{1,2,3}\")]]");
    let tags = td.exec("SELECT id FROM ar WHERE 10 = ANY(tags) ORDER BY id;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"1\")]]");
    let tags = td.exec("SELECT id FROM ar WHERE id <> ALL('{1}') ORDER BY id;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"2\")]]");
}
