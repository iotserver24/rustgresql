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
            let r = self.ex.execute(&stmt, &self.db).unwrap();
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
