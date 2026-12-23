// Debug: 300 lookups on the 20k-row table in-process vs through wire.
import { Sandbox } from 'e2b';
import { readFileSync } from 'node:fs';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });

const test = `

#[test]
fn idx_20k_debug() {
    let mut td = TestDb::new();
    let mut vals = String::new();
    for i in 0..20000 {
        if i > 0 { vals.push(','); }
        vals.push_str(&format!("({}, 'n{}')", i, i));
    }
    td.exec(&format!("CREATE TABLE t2 (id int, name text);"));
    td.exec(&format!("INSERT INTO t2 VALUES {};", vals));
    td.exec("CREATE INDEX t2_idx ON t2 (id);");
    // 300 point lookups
    let mut td2 = TestDb::new();
    let _ = td2;
    // reuse td: the table exists; run 300 lookups and time them
    let start = std::time::Instant::now();
    for i in 0..300 {
        let id = i * 60 % 20000;
        let r = td.exec(&format!("SELECT name FROM t2 WHERE id = {};", id));
        assert_eq!(r.len(), 1);
    }
    println!("IDX300_INPROC_MS: {}", start.elapsed().as_millis());
}
`;
const orig = readFileSync('src/tests.rs', 'utf8');
await sbx.files.write('/home/user/rustgres/src/tests.rs', orig + test);
await sbx.files.write('/home/user/rustgres/src/executor.rs', readFileSync('src/executor.rs'));
await sbx.files.write('/home/user/rustgres/src/storage.rs', readFileSync('src/storage.rs'));
const r = await sbx.commands.run('cd /home/user/rustgres && ulimit -v 4000000 && timeout 120 cargo test idx_20k_debug -- --nocapture 2>&1 | grep -E "IDX300|test result|panicked" -A1 | head -6', { timeoutMs: 300000,
  onStdout: d => process.stdout.write(d), onStderr: d => process.stderr.write(d) });
await sbx.files.write('/home/user/rustgres/src/tests.rs', orig);
await sbx.close?.();
