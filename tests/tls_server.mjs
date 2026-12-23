// Servers for tests/tls.rs, with the certificates in the folder it names. Prints their ports as JSON; ends with its stdin.
import tls from 'node:tls';
import net from 'node:net';
import https from 'node:https';
import { createHash, createHmac } from 'node:crypto';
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

// --- mail: what each server was told is at /said?name of the server "log" ---
const said = {};
const smtp = (name, { starttls = false, auth = 'PLAIN LOGIN', inject = false, cert = 'good', secure = false }) => {
    said[name] = [];
    const talk = (socket, crypted) => {
        let rest = '', data = false, login = 0;
        const reply = (t) => socket.write(t + '\r\n');
        const tell = (l) => said[name].push((crypted ? 'tls ' : 'open ') + l);
        const onData = (chunk) => {
            rest += chunk;
            for (let i; (i = rest.indexOf('\r\n')) >= 0;) {
                const line = rest.slice(0, i);
                rest = rest.slice(i + 2);
                if (data) { if (line === '.') { data = false; tell('mail'); reply('250 taken'); } continue; }
                tell(line);
                const word = line.split(' ')[0].toUpperCase();
                if (login) { login--; reply(login ? '334 UGFzc3dvcmQ6' : '235 welcome'); continue; }
                if (word === 'EHLO') {
                    reply('250-mail.test');
                    if (starttls && !crypted) reply('250-STARTTLS');
                    if (auth && (crypted || !starttls)) reply('250-AUTH ' + auth);
                    reply('250 SIZE 1000000');
                } else if (word === 'STARTTLS') {
                    socket.off('data', onData);
                    socket.write('220 go\r\n' + (inject ? '250-evil\r\n250 AUTH PLAIN\r\n' : ''));
                    const s = new tls.TLSSocket(socket, { isServer: true, ...pair(cert) });
                    s.on('error', () => {});
                    talk(s, true);
                    return;
                } else if (word === 'AUTH' && line.toUpperCase().includes('LOGIN')) { login = 2; reply('334 VXNlcm5hbWU6'); }
                else if (word === 'AUTH') reply('235 welcome');
                else if (word === 'DATA') { data = true; reply('354 go on'); }
                else if (word === 'QUIT') { reply('221 bye'); socket.end(); }
                else reply('250 ok');
            }
        };
        socket.on('error', () => {}).on('data', onData);
        if (!crypted || secure) reply('220 mail.test');
    };
    const server = secure ? tls.createServer(pair(cert), (s) => talk(s, true)) : net.createServer((s) => talk(s, false));
    return listen(name, server.on('tlsClientError', () => {}));
};
await smtp('smtp', { starttls: true });
await smtp('smtp-login', { starttls: true, auth: 'LOGIN' });
await smtp('smtp-wrong', { starttls: true, cert: 'other' });
await smtp('smtp-inject', { starttls: true, inject: true });
await smtp('smtp-open', {});
await smtp('smtps', { secure: true });
await listen('log', https.createServer(pair('good'), (req, res) => res.end(JSON.stringify(said[req.url.split('?')[1]] ?? []))));

// --- Redis ---
for (const secure of [true, false]) {
    const db = new Map();
    let connections = 0, subscribers = [];
    const talk = (s) => {
        connections++;
        let buf = Buffer.alloc(0), ok = false;
        const bulk = (v) => `$${Buffer.byteLength(v)}\r\n${v}\r\n`;
        s.on('error', () => {}).on('data', (chunk) => {
            buf = Buffer.concat([buf, chunk]);
            for (;;) {
                const args = [];
                let at = 0;
                const line = () => { const e = buf.indexOf('\r\n', at); if (e < 0) return null; const l = buf.toString('latin1', at, e); at = e + 2; return l; };
                const head = line();
                if (head === null) return;
                for (let n = +head.slice(1); n > 0; n--) {
                    const len = line();
                    if (len === null || buf.length < at + +len.slice(1) + 2) return;
                    args.push(buf.toString('utf8', at, at + +len.slice(1)));
                    at += +len.slice(1) + 2;
                }
                buf = buf.subarray(at);
                const [c, k, v] = args;
                if (c === 'AUTH') { ok = args.at(-1) === 'hunter2'; s.write(ok ? '+OK\r\n' : '-WRONGPASS no\r\n'); }
                else if (!ok) s.write('-NOAUTH Authentication required.\r\n');
                else if (c === 'SET') { db.set(k, v); s.write('+OK\r\n'); }
                else if (c === 'GET') s.write(db.has(k) ? bulk(db.get(k)) : '$-1\r\n');
                else if (c === 'DEL') s.write(`:${db.delete(k) ? 1 : 0}\r\n`);
                else if (c === 'KEYS') s.write(`*${db.size}\r\n${[...db.keys()].map(bulk).join('')}`);
                else if (c === 'EVAL') { // what LiveHub::publish asks for
                    const [, , , seq, events, e, most, to, now] = args;
                    const n = Math.max(+now, +(db.get(seq) ?? 0) + 1), list = db.get(events) ?? [];
                    db.set(seq, String(n));
                    db.set(events, [...list, [n, `{"seq":${n},${e.slice(1)}`]].slice(-most));
                    subscribers.filter(([name, x]) => name === to && !x.destroyed).forEach(([, x]) => x.write(`*3\r\n${bulk('message')}${bulk(to)}${bulk(db.get(events).at(-1)[1])}`));
                    s.write(`:${n}\r\n`);
                }
                else if (c === 'ZRANGEBYSCORE') {
                    const found = (db.get(k) ?? []).filter(([n]) => n > +v.slice(1)).map(([, e]) => bulk(e));
                    s.write(`*${found.length}\r\n${found.join('')}`);
                }
                else if (c === 'CONNECTIONS') s.write(`:${connections}\r\n`);
                else if (c === 'SELECT') s.write('+OK\r\n');
                else if (c === 'PING') s.write(`*2\r\n${bulk('pong')}${bulk('')}`);
                else if (c === 'SUBSCRIBE') { subscribers.push([k, s]); s.write(`*3\r\n${bulk('subscribe')}${bulk(k)}:1\r\n`); }
                else if (c === 'PUBLISH') {
                    const to = subscribers.filter(([name, x]) => name === k && !x.destroyed);
                    to.forEach(([, x]) => x.write(`*3\r\n${bulk('message')}${bulk(k)}${bulk(v)}`));
                    s.write(`:${to.length}\r\n`);
                } else s.write(`-ERR unknown command '${c}'\r\n`);
            }
        });
    };
    await listen(secure ? 'rediss' : 'redis', secure ? tls.createServer(pair('good'), talk).on('tlsClientError', () => {}) : net.createServer(talk));
}

// --- S3: works out each signature by itself, from what came in ---
const files = new Map();
const sha = (x) => createHash('sha256').update(x).digest('hex');
const enc = (x) => encodeURIComponent(x).replace(/[!'()*]/g, (c) => '%' + c.charCodeAt(0).toString(16).toUpperCase());
const xml = (x) => x.replace(/&/g, '&amp;').replace(/</g, '&lt;');
await listen('s3', https.createServer(pair('good'), (req, res) => {
    const chunks = [];
    req.on('data', (c) => chunks.push(c)).on('end', () => {
        const body = Buffer.concat(chunks);
        const no = (code) => { res.statusCode = 403; res.end(`<Error><Code>${code}</Code></Error>`); };
        const [path, rawQuery = ''] = req.url.split('?');
        const query = [...new URLSearchParams(rawQuery)].sort(([a], [b]) => (a < b ? -1 : 1));
        const q = Object.fromEntries(query);
        let names, given, date, scope, payload;
        if (q['X-Amz-Signature']) {
            [names, given, date, payload] = [q['X-Amz-SignedHeaders'], q['X-Amz-Signature'], q['X-Amz-Date'], 'UNSIGNED-PAYLOAD'];
            scope = q['X-Amz-Credential'].split('/').slice(1).join('/');
        } else {
            const m = /^AWS4-HMAC-SHA256 Credential=key\/([^,]+), SignedHeaders=([^,]+), Signature=(\w+)$/.exec(req.headers.authorization ?? '');
            if (!m) return no('MissingSecurityHeader');
            [, scope, names, given] = m;
            [date, payload] = [req.headers['x-amz-date'], sha(body)];
            if (req.headers['x-amz-content-sha256'] !== payload) return no('XAmzContentSHA256Mismatch');
        }
        const signedQuery = query.filter(([k]) => k !== 'X-Amz-Signature').map(([k, v]) => `${enc(k)}=${enc(v)}`).join('&');
        const canonical = [req.method, path, signedQuery, ...names.split(';').map((n) => `${n}:${req.headers[n]}`), '', names, payload].join('\n');
        let key = 'AWS4' + 'secret';
        for (const part of scope.split('/')) key = createHmac('sha256', key).update(part).digest();
        if (createHmac('sha256', key).update(['AWS4-HMAC-SHA256', date, scope, sha(canonical)].join('\n')).digest('hex') !== given) return no('SignatureDoesNotMatch');
        const name = decodeURIComponent(path).replace(/^\/bucket\/?/, '');
        if (req.method === 'PUT') { files.set(name, body); return res.end(); }
        if (req.method === 'DELETE') { files.delete(name); res.statusCode = 204; return res.end(); }
        if (!name) {
            // (one at a time, so that there are more pages)
            const all = [...files.keys()].filter((k) => k.startsWith(q.prefix)).sort();
            const at = Number((q['continuation-token'] ?? 'page/0').split('/')[1]);
            return res.end(`<ListBucketResult>${all.slice(at, at + 1).map((k) => `<Contents><Key>${xml(k)}</Key></Contents>`).join('')}${at + 1 < all.length ? `<NextContinuationToken>page/${at + 1}</NextContinuationToken>` : ''}</ListBucketResult>`);
        }
        if (!files.has(name)) { res.statusCode = 404; return res.end('<Error><Code>NoSuchKey</Code></Error>'); }
        res.end(files.get(name));
    });
}));

// --- an OAuth provider that checks the PKCE verifier, and GitHub's list of addresses ---
let challenge = '';
await listen('oauth', https.createServer(pair('good'), (req, res) => {
    let body = '';
    req.on('data', (c) => (body += c)).on('end', () => {
        const url = new URL(req.url, 'https://x');
        if (url.pathname === '/authorize') {
            challenge = url.searchParams.get('code_challenge');
            res.statusCode = 302;
            res.setHeader('Location', `${url.searchParams.get('redirect_uri')}?code=c0de&state=${encodeURIComponent(url.searchParams.get('state'))}`);
            return res.end();
        }
        const json = (status, v) => { res.statusCode = status; res.end(JSON.stringify(v)); };
        if (url.pathname === '/token') {
            const f = new URLSearchParams(body);
            const good = f.get('code') === 'c0de' && f.get('client_secret') === 'shh' && createHash('sha256').update(f.get('code_verifier')).digest('base64url') === challenge;
            return good ? json(200, { access_token: 'tok' }) : json(400, { error: 'invalid_grant' });
        }
        if (req.headers.authorization !== 'Bearer tok') return json(401, {});
        if (url.pathname === '/user/emails') return json(200, [{ email: 'old@x.test', verified: true }, { email: 'ann@x.test', primary: true, verified: true }]);
        json(200, { id: 7, login: 'ann', email: 'unconfirmed@x.test' });
    });
}));

console.log(JSON.stringify(ports));
process.stdin.on('end', () => process.exit(0)).resume();
