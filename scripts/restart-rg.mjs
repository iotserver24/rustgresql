// Restart rustgres in the sandbox with the fresh binary (poll-file pattern).
import { Sandbox } from 'e2b';

const sbx = await Sandbox.connect('i9kttimyqgofwo0uijk6m', { timeoutMs: 3_600_000 });
const script = [
  '#!/bin/bash',
  'pkill -x rustgres; sleep 0.5',
  'cd /home/user/rustgres && nohup ./target/release/rustgres 5433 > /tmp/rg.log 2>&1 &',
  'sleep 1',
  'if pgrep -x rustgres > /dev/null; then echo SERVER_UP; else echo SERVER_DOWN; cat /tmp/rg.log; fi',
].join('\n');
await sbx.files.write('/home/user/restart-rg.sh', script);
await sbx.commands.run('chmod +x /home/user/restart-rg.sh', 15000);
await sbx.commands.run('setsid nohup /home/user/restart-rg.sh > /home/user/rg.result 2>&1 < /dev/null &', 15000);
let out = null;
for (let i = 0; i < 20; i++) {
  await new Promise(r => setTimeout(r, 2000));
  const c = await sbx.commands.run('cat /home/user/rg.result 2>/dev/null', 20000).catch(() => null);
  if (c?.stdout?.includes('SERVER_')) { out = c.stdout.trim(); break; }
}
console.log(out || 'POLL_TIMEOUT');
await sbx.close?.();
