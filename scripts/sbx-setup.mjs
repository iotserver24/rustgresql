import { Sandbox } from 'e2b';
const sbx = await Sandbox.connect('i9kttimyqgofwo0uijk6m', { timeoutMs: 3_600_000 });
const sh = `#!/bin/bash
set -e
export DEBIAN_FRONTEND=noninteractive
sudo -n apt-get update -y
sudo -n apt-get install -y postgresql postgresql-client build-essential curl pkg-config libssl-dev
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
echo SETUP_DONE
`;
await sbx.files.write('/home/user/setup.sh', sh);
await sbx.commands.run('chmod +x /home/user/setup.sh && setsid nohup /home/user/setup.sh > /home/user/setup.out 2>&1 < /dev/null &', { timeoutMs: 20000 });
console.log('started');
try { await sbx.close(); } catch {}
