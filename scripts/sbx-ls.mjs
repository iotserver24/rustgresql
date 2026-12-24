// Peek at the sandbox filesystem without a full ship.
// usage: node scripts/sbx-ls.mjs "<shell command>"
import { Sandbox } from 'e2b';
const cmd = process.argv[2];
const id = process.argv[3] || 'i9kttimyqgofwo0uijk6m';
const sbx = await Sandbox.connect(id, { timeoutMs: 600_000 });
const r = await sbx.commands.run(cmd, 60000).catch(e => ({ stdout: 'ERR ' + e.message, stderr: '' }));
console.log(r.stdout || '');
if (r.stderr) console.log('STDERR: ' + r.stderr.slice(0, 500));
try { await sbx.close(); } catch {}
