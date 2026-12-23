// Debug: verify index scan actually engages.
import { Sandbox } from 'e2b';
import { readFileSync } from 'node:fs';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });

const test = `

#[test]
fn index_scan_debug() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE t (id int, name text);");
    let mut vals = String::new();
    for i in 0..1000 {
        if i > 0 { vals.push(','); }
        vals.push_str(&format!("({}, 'n{}')", i, i));
    }
    td.exec(&format!("INSERT INTO t VALUES {};", vals));
    td.exec("CREATE INDEX t_idx ON t (id);");
    // point lookup should be fast and correct
    let r = td.exec("SELECT name FROM t WHERE id = 500;");
    println!("IDX_RESULT: {:?}", r[0]);
}
`;
const orig = readFileSync('src/tests.rs', 'utf8');
await sbx.files.write('/home/user/rustgres/src/tests.rs', orig + test);
await sbx.files.write('/home/user/rustgres/src/executor.rs', readFileSync('src/executor.rs'));
const r = await sbx.commands.run('cd /home/user/rustgres && ulimit -v 4000000 && timeout 100 cargo test index_scan_debug -- --nocapture 2>&1 | grep -E "IDX_RESULT|test result|panicked" -A2 | head -8', { timeoutMs: 300000,
  onStdout: d => process.stdout.write(d), onStderr: d => process.stderr.write(d) });
await sbx.files.write('/home/user/rustgres/src/tests.rs', orig);
await sbx.close?.();
