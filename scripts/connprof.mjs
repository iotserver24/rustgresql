// Micro-profile the connection handshake: raw socket timing of each phase.
import { Sandbox } from 'e2b';

const sbx = await Sandbox.connect(process.argv[2], { timeoutMs: 3_600_000 });
const py = `
import socket, time
def timed_connect(port):
    t0 = time.time()
    s = socket.create_connection(('127.0.0.1', port))
    t1 = time.time()
    s.sendall(b'\\x00\\x00\\x00\\x08\\x04\\xd2\\x16\\x2f')  # SSLRequest
    r = s.recv(1)
    t2 = time.time()
    startup = b'\\x00\\x03\\x00\\x00' + b'user\\x00postgres\\x00\\x00'
    s.sendall(len(startup).to_bytes(4,'big') + startup)
    # read until ReadyForQuery 'Z'
    buf = b''
    while True:
        d = s.recv(4096)
        if not d: break
        buf += d
        if b'Z\\x00\\x00\\x00\\x05I' in buf: break
    t3 = time.time()
    s.close()
    return (t1-t0)*1000, (t2-t1)*1000, (t3-t2)*1000
for port, name in [(5433, 'rustgres'), (5432, 'pg18')]:
    if port == 5432:
        # pg needs the right startup with password; skip ssl
        t0 = time.time()
        s = socket.create_connection(('127.0.0.1', port))
        t1 = time.time()
        startup = b'\\x00\\x03\\x00\\x00' + b'user\\x00postgres\\x00database\\x00bench2\\x00\\x00'
        s.sendall(len(startup).to_bytes(4,'big') + startup)
        buf = b''
        while True:
            d = s.recv(4096)
            if not d: break
            buf += d
            if b'Z\\x00\\x00\\x00\\x05I' in buf: break
        t2 = time.time()
        s.close()
        print(f'{name}: connect={1000*(t1-t0):.1f}ms startup_full={1000*(t2-t1):.1f}ms')
    else:
        c1, c2, c3 = timed_connect(port)
        print(f'{name}: connect={c1:.1f}ms ssl_reply={c2:.1f}ms startup_to_ready={c3:.1f}ms')
`;
await sbx.files.write('/tmp/connprof.py', py);
const r = await sbx.commands.run('python3 /tmp/connprof.py', { timeoutMs: 60000,
  onStdout: d => process.stdout.write(d), onStderr: d => process.stderr.write(d) });
console.log(r.stdout);
await sbx.close?.();
