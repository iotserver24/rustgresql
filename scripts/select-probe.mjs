// Probe the actual select() path with an index present.
import { Sandbox } from 'e2b';
import { readFileSync } from 'node:fs';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });

const test = `

#[test]
fn select_path_probe() {
    let mut td = TestDb::new();
    // same shape as the wire bench: 20k rows, ONE insert statement
    let mut vals = String::new();
    for i in 0..20000 {
        if i > 0 { vals.push(','); }
        vals.push_str(&format!("({}, 'n{}')", i, i));
    }
    td.exec("CREATE TABLE s1 (id int, name text);");
    td.exec(&format!("INSERT INTO s1 VALUES {};", vals));
    td.exec("CREATE INDEX s1_idx ON s1 (id);");

    // confirm index exists
    let st = crate::storage::lock(&td.db);
    let t = st.get_table("s1").unwrap();
    println!("IDX: {} entries {}", t.indexes.len(), t.indexes.keys().next().map(|k| t.indexes.get(k).map(|i| i.map.len()).unwrap_or(0)).unwrap_or(0));
    drop(st);

    // run the REAL select path (Executor::execute) 20 times
    let start = std::time::Instant::now();
    for i in 0..20 {
        let id = i * 60 % 20000;
        let stmts = parser::parse(&format!("SELECT name FROM s1 WHERE id = {};", id)).unwrap();
        let mut ex = Executor::new();
        let r = ex.execute(&stmts[0], &td.db).unwrap();
        assert_eq!(r.rows.len(), 1, "row {} missing", id);
    }
    println!("SELECT20_EXEC_MS: {}", start.elapsed().as_millis());
}
`;
const orig = readFileSync('src/tests.rs', 'utf8');
await sbx.files.write('/home/user/rustgres/src/tests.rs', orig + test);
const r = await sbx.commands.run('cd /home/user/rustgres && ulimit -v 4000000 && timeout 150 cargo test select_path_probe -- --nocapture 2>&1 | grep -E "IDX:|SELECT20|test result|panicked" -A1 | head -8', { timeoutMs: 400000,
  onStdout: d => process.stdout.write(d), onStderr: d => process.stderr.write(d) });
await sbx.files.write('/home/user/rustgres/src/tests.rs', orig);
await sbx.close?.();
