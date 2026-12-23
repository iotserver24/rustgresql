// Add a CASE execution test to tests.rs, run cargo test in sandbox (single RPC).
import { Sandbox } from 'e2b';
import { readFileSync } from 'node:fs';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });
const orig = readFileSync('src/tests.rs', 'utf8');
const extra = `

#[test]
fn case_execution_updates() {
    let mut td = TestDb::new();
    td.exec("CREATE TABLE shop_items (price_coins int, updated_at text, active bool);");
    td.exec("INSERT INTO shop_items VALUES (10, 'old', true), (200, 'old', true), (400, 'old', false);");
    // statement with timeout guard at the test level: run in a thread
    let h = std::thread::spawn(move || {
        let mut td2 = TestDb::new();
        td2.exec("CREATE TABLE s (p int, a bool);");
        td2.exec("INSERT INTO s VALUES (10, true), (200, true), (400, false);");
        let tags = td2.exec(
            "UPDATE s SET p = CASE WHEN p <= 15 THEN 250 WHEN p <= 50 THEN 350 WHEN p <= 120 THEN 500 WHEN p <= 300 THEN 800 ELSE LEAST(GREATEST(p * 3, 1200), 2500) END WHERE a = true;",
        );
        println!("CASE_TAGS: {:?}", tags);
        let r = td2.exec("SELECT p FROM s ORDER BY p;");
        println!("CASE_ROWS: {:?}", r[0]);
    }).unwrap();
    match h.join() {
        Ok(()) => println!("CASE_DONE"),
        Err(_) => println!("CASE_PANICKED"),
    }
}
`;
await sbx.files.write('/home/user/rustgres/src/tests.rs', orig + extra);
const r = await sbx.commands.run('cd /home/user/rustgres && ulimit -v 4000000 && timeout 120 cargo test case_execution -- --nocapture 2>&1 | tail -12', { timeoutMs: 300000,
  onStdout: d => process.stdout.write(d), onStderr: d => process.stderr.write(d) });
await sbx.files.write('/home/user/rustgres/src/tests.rs', orig);
await sbx.close?.();
