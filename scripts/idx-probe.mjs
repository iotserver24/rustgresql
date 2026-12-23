// Probe plan_index_scan directly.
import { Sandbox } from 'e2b';
import { readFileSync } from 'node:fs';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });

const test = `

#[test]
fn idx_planner_probe() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE t3 (id int, name text);");
    let mut vals = String::new();
    for i in 0..100 {
        if i > 0 { vals.push(','); }
        vals.push_str(&format!("({}, 'n{}')", i, i));
    }
    td.exec(&format!("INSERT INTO t3 VALUES {};", vals));
    td.exec("CREATE INDEX t3_idx ON t3 (id);");
    // inspect the index through storage
    let st = crate::storage::lock(&td.db);
    let t = st.get_table("t3").unwrap();
    println!("INDEX_COUNT: {}", t.indexes.len());
    if let Some(idx) = t.indexes.get("t3_idx") {
        println!("IDX_ENTRIES: {} col={}", idx.map.len(), idx.column);
    }
    drop(st);
    // now parse a WHERE and test the planner
    let stmts = parser::parse("SELECT name FROM t3 WHERE id = 50;").unwrap();
    if let crate::ast::Statement::Select(sel) = &stmts[0] {
        if let Some(w) = &sel.where_clause {
            println!("WHERE_SHAPE: {:?}", w);
            let st2 = crate::storage::lock(&td.db);
            let t2 = st2.get_table("t3").unwrap();
            match crate::executor::plan_index_scan_pub(w, &t2) {
                Some(rows) => println!("PLAN_HIT: {} rows", rows.len()),
                None => println!("PLAN_MISS"),
            }
        } else {
            println!("NO_WHERE");
        }
    }
}
`;
const orig = readFileSync('src/tests.rs', 'utf8');
await sbx.files.write('/home/user/rustgres/src/tests.rs', orig + test);
// expose plan_index_scan for the test
const ex = readFileSync('src/executor.rs', 'utf8');
await sbx.files.write('/home/user/rustgres/src/executor.rs', ex.replace('fn plan_index_scan(', 'pub fn plan_index_scan_pub(').replace('plan_index_scan(w, &table)', 'plan_index_scan_pub(w, &table)'));
const r = await sbx.commands.run('cd /home/user/rustgres && ulimit -v 4000000 && timeout 100 cargo test idx_planner_probe -- --nocapture 2>&1 | grep -E "INDEX_COUNT|IDX_ENTRIES|WHERE_SHAPE|PLAN_|NO_WHERE|error" -A1 | head -10', { timeoutMs: 300000,
  onStdout: d => process.stdout.write(d), onStderr: d => process.stderr.write(d) });
await sbx.files.write('/home/user/rustgres/src/tests.rs', orig);
await sbx.files.write('/home/user/rustgres/src/executor.rs', ex);
await sbx.close?.();
