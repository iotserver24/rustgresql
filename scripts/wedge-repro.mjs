// Isolate the wedge: test each ALTER variant from 0021 through a temp binary run.
// Simpler: add a proper test file with the exact statements.
import { Sandbox } from 'e2b';
import { readFileSync } from 'node:fs';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });

// Write a standalone parse test as an extra test module (not touching tests.rs)
const t = `
#[test]
fn wedge_repro() {
    let stmts = vec![
        "ALTER TABLE \\"w2g_rooms\\" ADD COLUMN IF NOT EXISTS \\"room_name\\" text NOT NULL DEFAULT '';",
        "ALTER TABLE \\"w2g_rooms\\" ALTER COLUMN \\"anime_id\\" DROP NOT NULL;",
    ];
    for s in &stmts {
        let r = std::panic::catch_unwind(|| {
            let parsed = crate::parser::parse(s);
            println!("parse [{}] -> {:?}", &s[..40], parsed.is_ok());
        });
        if r.is_err() { println!("HANG/PANIC on: {}", &s[..40]); break; }
    }
}
`;
await sbx.files.write('/home/user/rustgres/src/wedge_test.rs', 'use crate::parser;\n' + t);
const main = readFileSync('src/main.rs', 'utf8');
if (!main.includes('mod wedge_test')) {
  await sbx.files.write('/home/user/rustgres/src/main.rs', main.replace('#[cfg(test)]\npub mod tests;', '#[cfg(test)]\npub mod tests;\n#[cfg(test)]\nmod wedge_test;'));
}
const r = await sbx.commands.run('sh -c "cd /home/user/rustgres && ulimit -v 4000000 && timeout 30 cargo test wedge_repro -- --nocapture 2>&1 | tail -6"', { timeoutMs: 120000,
  onStdout: d => process.stdout.write(d), onStderr: d => process.stderr.write(d) });
// restore main.rs
await sbx.files.write('/home/user/rustgres/src/main.rs', main);
await sbx.close?.();
