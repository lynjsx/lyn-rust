// Servers for tests/tls.rs, with the certificates in the folder it names. Prints their ports as JSON; ends with its stdin.
import tls from 'node:tls';
import net from 'node:net';
import https from 'node:https';
import { readFileSync } from 'node:fs';

const dir = process.argv[2];
const pair = (name) => ({ key: readFileSync(`${dir}/${name}.key`), cert: readFileSync(`${dir}/${name}.pem`) });
const ports = {};
const listen = (name, server) => new Promise((ok) => server.on('error', () => {}).listen(0, '127.0.0.1', () => { ports[name] = server.address().port; ok(); }));

const answer = (req, res) => {
    const chunks = [];
    req.on('data', (c) => chunks.push(c)).on('end', () => {
        const body = Buffer.concat(chunks);
        if (req.url === '/big') return res.end(Buffer.alloc(3_000_000, 'x'));
        res.setHeader('x-sni', String(req.socket.servername));
        res.setHeader('x-tls', req.socket.getProtocol());
        res.setHeader('x-host', req.headers.host);
        res.end(`${req.method} ${req.url} ${body.length}`);
    });
};
for (const name of ['good', 'other', 'expired', 'selfsigned', 'unknown', 'client']) {
    await listen(name, https.createServer(pair(name), answer).on('tlsClientError', () => {}));
}
await listen('tls12', https.createServer({ ...pair('good'), maxVersion: 'TLSv1.2' }, answer));
await listen('tls11', https.createServer({ ...pair('good'), minVersion: 'TLSv1', maxVersion: 'TLSv1.1', ciphers: 'DEFAULT@SECLEVEL=0' }, answer).on('tlsClientError', () => {}));
await listen('plain', net.createServer((s) => s.on('error', () => {}).end('HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nno')));
await listen('silent', net.createServer((s) => s.on('error', () => {})));
// A byte of a handshake record now and then
await listen('drip', net.createServer((s) => {
    const bytes = [0x16, 3, 3, 0x40, 0];
    const t = setInterval(() => s.write(Buffer.from([bytes.shift() ?? 2])), 60);
    s.on('error', () => {}).on('close', () => clearInterval(t));
}));
// The connection is cut in the middle of an answer without a length, and ended as it should be
for (const name of ['cut', 'ended']) {
    const server = net.createServer((raw) => {
        raw.on('error', () => {});
        const s = new tls.TLSSocket(raw, { isServer: true, ...pair('good') });
        s.on('error', () => {}).once('data', () => s.write('HTTP/1.1 200 OK\r\n\r\nhalf of it', () => {
            if (name === 'cut') setTimeout(() => raw.destroy(), 30); else s.end();
        }));
    });
    await listen(name, server);
}

console.log(JSON.stringify(ports));
process.stdin.on('end', () => process.exit(0)).resume();
