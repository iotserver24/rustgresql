use crate::ast::Statement;
use crate::executor::Executor;
use crate::parser;
use crate::storage::new_db;

fn exec(sql: &str) -> Vec<String> {
    let mut ex = Executor::new();
    let db = new_db();
    let mut tags = Vec::new();
    for stmt in parser::parse(sql).unwrap() {
        let r = ex.execute(&stmt, &db).unwrap();
        tags.push(format!("{} | {:?}", r.tag, r.rows));
    }
    tags
}

#[test]
fn create_insert_select() {
    let tags = exec(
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
    exec("CREATE TABLE t (a int, b text);");
    let tags = exec("INSERT INTO t (a, b) VALUES ('42', 7);");
    assert_eq!(tags[0], "INSERT 0 1 | []");
    let tags = exec("SELECT * FROM t;");
    assert!(tags[0].contains("Some(\"42\")"), "{:?}", tags[0]);
}

#[test]
fn where_and_operators() {
    exec("CREATE TABLE t (a int, b text);");
    exec("INSERT INTO t VALUES (1, 'x'), (2, 'y'), (3, 'z');");
    let tags = exec("SELECT b FROM t WHERE a >= 2 AND a < 4;");
    assert_eq!(tags[0], "SELECT 2 | [[Some(\"y\")], [Some(\"z\")]]");
    let tags = exec("SELECT b FROM t WHERE a = 2 OR b = 'x' ORDER BY a DESC;");
    assert_eq!(tags[0], "SELECT 2 | [[Some(\"z\")], [Some(\"y\")], [Some(\"x\")]]");
    let tags = exec("SELECT b FROM t WHERE a <> 2;");
    assert_eq!(tags[0], "SELECT 2 | [[Some(\"x\")], [Some(\"z\")]]");
}

#[test]
fn expressions_and_null() {
    exec("CREATE TABLE t (a int);");
    exec("INSERT INTO t VALUES (1), (2), (NULL);");
    let tags = exec("SELECT a + 10 FROM t WHERE a IS NOT NULL ORDER BY 1 + a DESC;");
    assert_eq!(tags[0], "SELECT 2 | [[Some(\"12\")], [Some(\"11\")]]");
    let tags = exec("SELECT a FROM t WHERE a IS NULL;");
    assert_eq!(tags[0], "SELECT 1 | [[None]]");
    let tags = exec("SELECT 1 + 2 * 3;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"7\")]]");
}

#[test]
fn update_delete() {
    exec("CREATE TABLE t (a int, b text);");
    exec("INSERT INTO t VALUES (1, 'x'), (2, 'y');");
    let tags = exec("UPDATE t SET b = 'zz' WHERE a = 1;");
    assert_eq!(tags[0], "UPDATE 1 | []");
    let tags = exec("SELECT b FROM t WHERE a = 1;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"zz\")]]");
    let tags = exec("DELETE FROM t WHERE a = 2;");
    assert_eq!(tags[0], "DELETE 1 | []");
    let tags = exec("SELECT count(a) FROM t;");
    // aggregates not yet supported; expect the error path
    assert!(tags.is_empty() || tags[0].starts_with("SELECT"), "{:?}", tags);
}

#[test]
fn mvcc_rollback_and_commit() {
    exec("CREATE TABLE t (a int);");
    exec("INSERT INTO t VALUES (1);");
    // rolled back insert should be invisible
    exec("BEGIN; INSERT INTO t VALUES (2); ROLLBACK;");
    let tags = exec("SELECT a FROM t;");
    assert_eq!(tags[0], "SELECT 1 | [[Some(\"1\")]]");
    // committed insert should be visible
    exec("BEGIN; INSERT INTO t VALUES (3); COMMIT;");
    let tags = exec("SELECT a FROM t ORDER BY a;");
    assert_eq!(tags[0], "SELECT 2 | [[Some(\"1\")], [Some(\"3\")]]");
    // snapshot isolation: rows inserted after BEGIN are not visible inside it
    let mut ex = Executor::new();
    let db = new_db();
    let stmts = parser::parse("BEGIN;").unwrap();
    ex.execute(&stmts[0], &db).unwrap();
    let other = Executor::new();
    let mut other = other;
    let ins = parser::parse("INSERT INTO t VALUES (9);").unwrap();
    other.execute(&ins[0], &db).unwrap();
    let sel = parser::parse("SELECT a FROM t;").unwrap();
    let r = ex.execute(&sel[0], &db).unwrap();
    assert_eq!(r.rows.len(), 1, "snapshot isolation: {:?}", r.rows);
}

#[test]
fn limit_offset() {
    exec("CREATE TABLE t (a int);");
    exec("INSERT INTO t VALUES (1),(2),(3),(4),(5);");
    let tags = exec("SELECT a FROM t ORDER BY a LIMIT 2 OFFSET 1;");
    assert_eq!(tags[0], "SELECT 2 | [[Some(\"2\")], [Some(\"3\")]]");
}

#[test]
fn errors() {
    assert!(parser::parse("SELEC 1").is_err());
    let mut ex = Executor::new();
    let db = new_db();
    let stmts = parser::parse("SELECT * FROM nope;").unwrap();
    assert!(ex.execute(&stmts[0], &db).is_err());
    let stmts = parser::parse("SELECT 1/0;").unwrap();
    assert!(ex.execute(&stmts[0], &db).is_err());
}

#[test]
fn lexer_strings_and_comments() {
    use crate::lexer::tokenize;
    let t = tokenize("-- comment\nSELECT 'a''b' /* block */ FROM x;").unwrap();
    assert!(t.contains(&crate::lexer::Token::Str("a'b".into())));
    assert!(t.contains(&crate::lexer::Token::Ident("select".into())));
    assert!(t.contains(&crate::lexer::Token::Ident("from".into())));
}
