// GET /api/whatsapp/providers/{id}/qr and POST .../restart on both backends, with a stand-in for the gateways on this
// machine. Compared: the responses and the requests each backend makes. No real gateway or phone is contacted.
// The legacy route reads a WAHA refusal (422) as bytes and loses the session state; the Rust one reads it, so that
// case is checked on the Rust side only.
import { createServer } from 'node:http';
import { readFileSync } from 'node:fs';
import { check, finish, scenario, seed, weak } from './write-diff.mjs';

const GATE = 'http://127.0.0.1:3201';
// The first part of the path chooses how the gateway behaves.
const gate = (mode, path) => {
  const picture = [200, 'gambar-qr', 'image/png'];
  if (mode === 'err') return [500, { message: 'rusak' }];
  if (mode === 'text') return [502, 'Bad gateway'];
  if (path.endsWith('/auth/qr')) return mode === 'linked' ? [422, { status: 'WORKING' }] : picture;
  if (path.endsWith('/qr.png')) return picture;
  if (path.endsWith('/app/login')) {
    if (mode === 'linked') return [200, { code: 'ALREADY_LOGGED_IN', message: 'sudah masuk' }];
    if (mode === 'refuse') return [200, { code: 'FAILED', message: 'ditolak' }];
    return [200, { code: 'SUCCESS', results: { qr_link: `${GATE}/ok/qr.png` } }];
  }
  if (mode === 'refuse') return [200, { status: false, msg: 'ditolak' }];
  if (mode === 'broken') return [200, { error: 'hanya error' }];
  if (mode === 'nologout' && path.endsWith('/logout')) return [500, {}];
  return [200, { status: true, qrcode: 'data:image/png;base64,QUJD' }];
};
const BAILEYS = {
  ok: [200, { status: 'qrcode', qrcode: 'data:image/png;base64,QUJD' }],
  linked: [422, { status: 'connected' }],
  waiting: [503, { status: 'WAITING' }],
  refuse: [500, { message: 'rusak' }],
  text: [502, 'Bad gateway'],
};
let baileys = 'ok';
const calls = { legacy: [], rust: [] };
const serve = (choose) => createServer((req, res) => {
  let body = '';
  req.on('data', (chunk) => { body += chunk; });
  req.on('end', () => {
    const side = req.headers['user-agent'] === 'salfanet-radius' ? 'rust' : 'legacy';
    calls[side].push({ method: req.method, url: req.url, authorization: req.headers.authorization, key: req.headers['x-api-key'], body });
    const [status, answer, type = 'application/json'] = choose(req);
    res.writeHead(status, { 'content-type': type });
    res.end(typeof answer === 'string' ? answer : JSON.stringify(answer));
  });
});
const servers = [
  [serve((req) => { const url = new URL(req.url, GATE); return gate(url.pathname.split('/')[1], url.pathname); }), 3201],
  [serve(() => BAILEYS[baileys]), 4000],
];
for (const [server, port] of servers) await new Promise((done) => server.listen(port, '127.0.0.1', done));
const gateway = (label, count) => {
  if (calls.legacy.length !== count) weak(`${label}: legacy made ${calls.legacy.length} gateway calls, expected ${count}`);
  check(`${label}: ${count} gateway calls`, calls.legacy, calls.rust);
  calls.legacy.length = 0;
  calls.rust.length = 0;
};

const lit = (v) => (v === null ? 'NULL' : `'${String(v).replace(/\\/g, '\\\\').replace(/'/g, "''")}'`);
await seed(`CREATE TABLE wad_kept_providers AS SELECT * FROM whatsapp_providers`);
await seed(`DELETE FROM whatsapp_providers`);
let n = 0;
const add = async (type, url, key, sender = null, active = 1) => {
  const id = `wad_p${++n}`;
  await seed(`INSERT INTO whatsapp_providers (id, name, type, apiKey, apiUrl, senderNumber, isActive, priority, createdAt, updatedAt)
    VALUES ('${id}', '${id}', '${type}', ${lit(key)}, ${lit(url)}, ${lit(sender)}, ${active}, ${n}, NOW(3), NOW(3))`);
  return id;
};
const qr = (id, note, status, extra = {}) => ({ method: 'GET', path: `/api/whatsapp/providers/${id}/qr`, actor: 'super', note, expect: { status }, ...extra });
const restart = (id, note, status, extra = {}) => ({ method: 'POST', path: `/api/whatsapp/providers/${id}/restart`, actor: 'super', note, expect: { status }, ...extra });

const off = await add('waha', `${GATE}/ok`, 'k', null, 0);
const fonnte = await add('fonnte', `${GATE}/ok`, 'k');
await scenario('device: ditolak', [
  qr(off, 'tanpa sesi', 401, { actor: null }),
  { ...qr(off, 'viewer', 403), actor: 'viewer', expect: undefined },
  restart(off, 'tanpa sesi', 401, { actor: null }),
  { ...restart(off, 'viewer', 403), actor: 'viewer', expect: undefined },
  qr('tidak-ada', 'tidak ada', 404),
  restart('tidak-ada', 'tidak ada', 404),
  qr(off, 'tidak aktif', 400),
  qr(fonnte, 'jenis tanpa QR', 400),
  restart(fonnte, 'jenis tanpa restart', 400),
]);
gateway('ditolak', 0);

const QR = {
  mpwa: ['kunci', '6281', { ok: [200, 1], refuse: [400, 1], broken: [400, 1], err: [500, 1], text: [500, 1] }],
  waha: ['kunci-waha', null, { ok: [200, 1], err: [500, 1], text: [500, 1] }],
  gowa: ['user:sandi', null, { ok: [200, 2], linked: [422, 1], refuse: [400, 1], err: [500, 1] }],
};
for (const [type, [key, sender, modes]] of Object.entries(QR)) {
  for (const [mode, [status, count]] of Object.entries(modes)) {
    const id = await add(type, `${GATE}/${mode}`, key, sender);
    await scenario(`qr: ${type}`, [qr(id, mode, status)]);
    gateway(`qr ${type} ${mode}`, count);
  }
}
const inBaileys = await add('baileys', '', '');
for (const [mode, status] of Object.entries({ ok: 200, linked: 422, waiting: 202, refuse: 400, text: 400 })) {
  baileys = mode;
  await scenario('qr: baileys', [qr(inBaileys, mode, status)]);
  gateway(`qr baileys ${mode}`, 1);
}

// A restart logs out first, and goes on when that fails.
for (const [type, key] of [['waha', 'kunci-waha'], ['gowa', 'user:sandi']]) {
  for (const [mode, status] of Object.entries({ ok: 200, nologout: 200, err: 500 })) {
    const id = await add(type, `${GATE}/${mode}`, key);
    await scenario(`restart: ${type}`, [restart(id, mode, status)]);
    gateway(`restart ${type} ${mode}`, 2);
  }
}
for (const [mode, status] of Object.entries({ ok: 200, text: 500 })) {
  baileys = mode;
  await scenario('restart: baileys', [restart(inBaileys, mode, status)]);
  gateway(`restart baileys ${mode}`, 1);
}

const { tokens } = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const headers = { cookie: `next-auth.session-token=${tokens.admin.super}` };
const RUST = process.env.RUST_URL || 'http://127.0.0.1:3102';
const linked = await add('waha', `${GATE}/linked`, 'k');
const refusal = await fetch(`${RUST}/api/whatsapp/providers/${linked}/qr`, { headers });
check('waha sudah tersambung: status', 422, refusal.status);
check('waha sudah tersambung: isi', { error: '✅ Device sudah tersambung! Session status: WORKING', status: 'WORKING', details: { status: 'WORKING' } }, await refusal.json());
calls.rust.length = 0;

// A Rust backend without RUST_WHATSAPP_ENABLED=true contacts nothing.
if (process.env.RUST_OFF_URL) {
  for (const [method, path] of [['GET', `${linked}/qr`], ['POST', `${linked}/restart`]]) {
    const response = await fetch(`${process.env.RUST_OFF_URL}/api/whatsapp/providers/${path}`, { method, headers });
    check(`sakelar mati: ${method} ${path.split('/')[1]} 503`, 503, response.status);
  }
  gateway('sakelar mati', 0);
} else weak('RUST_OFF_URL is not set');

await seed(`DELETE FROM whatsapp_providers`);
await seed(`INSERT INTO whatsapp_providers SELECT * FROM wad_kept_providers`);
await seed(`DROP TABLE wad_kept_providers`);
for (const [server] of servers) { server.closeAllConnections(); server.close(); }
await finish();
