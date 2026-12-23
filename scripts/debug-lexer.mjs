// Quick parser REPL: tokenize+parse a query and print the AST debug.
import { Sandbox } from 'e2b';
import { readFileSync } from 'node:fs';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });

// Add a tiny debug bin? Simpler: use cargo test with a temporary test that prints tokens.
const test = `
#[test]
fn debug_concat_tokens() {
    let toks = crate::lexer::tokenize("SELECT 'a' || 'b';").unwrap();
    println!("{:?}", toks);
    let stmts = crate::parser::parse("SELECT 'a' || 'b';").unwrap();
    println!("{:?}", stmts);
}
`;
const orig = readFileSync('src/tests.rs', 'utf8');
await sbx.files.write('/home/user/rustgres/src/tests.rs', orig + test);
const r = await sbx.commands.run('sh -c "cd /home/user/rustgres && ulimit -v 4000000 && cargo test debug_concat_tokens -- --nocapture 2>&1 | tail -15"', { timeoutMs: 600000,
  onStdout: d => process.stdout.write(d), onStderr: d => process.stderr.write(d) });
console.log('EXIT=' + r.exitCode);
// restore original tests
await sbx.files.write('/home/user/rustgres/src/tests.rs', orig);
await sbx.close?.();
