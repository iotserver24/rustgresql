// Debug: check server log after EOF, and send query byte-exact.
import { Sandbox } from 'e2b';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });
const run = (cmd, timeoutMs = 120000) =>
  sbx.commands.run(cmd, { timeoutMs, onStdout: d => process.stdout.write(d), onStderr: d => process.stderr.write(d) });

const py = `
import socket, binascii
s = socket.create_connection(('127.0.0.1', 5433))
def pkt(payload): s.sendall(payload)
def rd(n):
    b = b''
    while len(b) < n:
        c = s.recv(n - len(b))
        if not c: raise EOFError
        b += c
    return b
pkt(b'\\x00\\x00\\x00\\x08\\x04\\xd2\\x16\\x2f'); rd(1)
startup = b'\\x00\\x03\\x00\\x00' + b'user\\x00postgres\\x00\\x00'
pkt(len(startup).to_bytes(4,'big') + startup)
while True:
    t = rd(1); ln = int.from_bytes(rd(4), 'big'); rd(ln - 4)
    if t == b'Z': break
q = b'SELECT 1;'
pkt(b'Q' + (4 + len(q) + 1).to_bytes(4, 'big') + q + b'\\x00')
while True:
    t = rd(1)
    if not t: print('EOF'); break
    ln = int.from_bytes(rd(4), 'big')
    body = rd(ln - 4)
    print('msg', t, ln, binascii.hexlify(body).decode())
    if t == b'Z': break
`;
await sbx.files.write('/tmp/dump2.py', py);
const q = await run('python3 /tmp/dump2.py');
console.log('EXIT=' + q.exitCode);
await run('cat /tmp/rustgres.log');
await sbx.close?.();
