// POST /api/whatsapp/send, POST /api/whatsapp/providers/{id}/test and GET .../status on both backends, each on its own
// copy of the database, with a stand-in for the gateways on this machine. Compared: the responses, the requests each
// backend makes to the gateway and the whatsapp_history rows. Gateways with a fixed address cannot be pointed here:
// only their refusals of bad settings are compared. No message reaches a real phone or gateway.
import { createServer } from 'node:http';
import { readFileSync } from 'node:fs';
import { check, compareTables, finish, mask, scenario, seed, weak } from './write-diff.mjs';

mask(/Test Time: \d\d [A-Za-z]{3} \d{4} \d\d:\d\d/g, 'Test Time: <t>');

// The first part of the path chooses the answer of the gateway.
const ANSWERS = {
  ok: [200, { status: true, success: true, code: 'SUCCESS', message: 'terkirim', results: [{ name: 'HP', device: '628@s' }], info: [{ body: '6281', status: 'Connected' }] }, [{ name: 'default', status: 'WORKING', me: { id: '628@c', pushName: 'Toko' } }]],
  err: [500, { message: 'rusak' }, { message: 'rusak' }],
  text: [502, 'Bad gateway', 'Bad gateway'],
  refuse: [200, { status: false, success: false, code: 'FAILED', message: 'ditolak', info: [{ body: '6281', status: 'Disconnected' }] }, [{ name: 'default', status: 'SCAN_QR_CODE' }]],
  bare: [200, { status: false, success: false, code: 'SUCCESS', results: [] }, []],
  word: [200, { status: 'error', data: [{ body: 'lain', status: 'Connected' }] }, [{ name: 'lain', status: 'WORKING' }]],
};
let baileys = 'ok';
const calls = { legacy: [], rust: [] };
const timeless = (text) => text
  .replace(/Test Time: \d\d [A-Za-z]{3} \d{4} \d\d:\d\d/g, 'Test Time: <t>')
  .replace(/Test\+Time%3A\+\d\d\+[A-Za-z]{3}\+\d{4}\+\d\d%3A\d\d/g, 'Test+Time%3A+<t>');
const serve = (choose) => createServer((req, res) => {
  let body = '';
  req.on('data', (chunk) => { body += chunk; });
  req.on('end', () => {
    const side = req.headers['user-agent'] === 'salfanet-radius' ? 'rust' : 'legacy';
    calls[side].push({ method: req.method, url: timeless(req.url), authorization: req.headers.authorization, key: req.headers['x-api-key'], body: timeless(body) });
    const [status, answer, sessions] = ANSWERS[choose(req)];
    const out = req.url.endsWith('/api/sessions') ? sessions : answer;
    res.writeHead(status, { 'content-type': 'application/json' });
    res.end(typeof out === 'string' ? out : JSON.stringify(out));
  });
});
const servers = [[serve((req) => req.url.split('/')[1]), 3201], [serve(() => baileys), 4000]];
for (const [server, port] of servers) await new Promise((done) => server.listen(port, '127.0.0.1', done));
const GATE = 'http://127.0.0.1:3201';
const gateway = (label, count) => {
  if (calls.legacy.length !== count) weak(`${label}: legacy made ${calls.legacy.length} gateway calls, expected ${count}`);
  check(`${label}: ${count} gateway calls`, calls.legacy, calls.rust);
  calls.legacy.length = 0;
  calls.rust.length = 0;
};

const TABLES = ['whatsapp_history'];
const lit = (v) => (v === null || v === undefined ? 'NULL' : `'${String(v).replace(/\\/g, '\\\\').replace(/'/g, "''")}'`);
// Later steps of the job use the same legacy database.
for (const table of ['whatsapp_providers', 'whatsapp_history']) {
  await seed(`CREATE TABLE was_kept_${table} AS SELECT * FROM ${table}`);
  await seed(`DELETE FROM ${table}`);
}

let n = 0;
const add = async ([type, url, key, sender], active = 1, priority = 0) => {
  const id = `was_p${++n}`;
  await seed(`INSERT INTO whatsapp_providers (id, name, type, apiKey, apiUrl, senderNumber, isActive, priority, createdAt, updatedAt)
    VALUES ('${id}', 'P${n} ${type}', '${type}', ${lit(key)}, ${lit(url)}, ${lit(sender)}, ${active}, ${priority}, NOW(3), NOW(3))`);
  return id;
};
const use = async (...list) => {
  await seed(`UPDATE whatsapp_providers SET isActive = 0`);
  for (const [i, provider] of list.entries()) await add(provider, 1, i);
};
// Its own address each time: the send route allows 20 requests a minute from one.
let address = 0;
const send = (body, note, expect, extra = {}) => ({ method: 'POST', path: '/api/whatsapp/send', actor: 'super', headers: { 'x-forwarded-for': `203.0.113.${++address}` }, body, note, expect, ...extra });
const test = (id, note, expect, extra = {}) => ({ method: 'POST', path: `/api/whatsapp/providers/${id}/test`, actor: 'super', body: { phone: '0812-3456' }, note, expect, ...extra });
const status = (id, note, expect) => ({ method: 'GET', path: `/api/whatsapp/providers/${id}/status`, actor: 'super', note, expect });
const MESSAGE = { phone: '0812-3456', message: 'Halo é "q" & 100%' };

await use();
await scenario('whatsapp: ditolak', [
  send(MESSAGE, 'tanpa sesi', { status: 401 }, { actor: null }),
  send(MESSAGE, 'viewer', undefined, { actor: 'viewer' }),
  send('{', 'JSON rusak', { status: 500 }, { statusOnly: true }),
  send({}, 'kosong', { status: 400 }),
  send({ phone: '08', message: '' }, 'pesan kosong', { status: 400 }),
  send(MESSAGE, 'tanpa penyedia', { status: 500, error: 'No active WhatsApp providers configured' }),
  test('tidak-ada', 'tanpa sesi', { status: 401 }, { actor: null }),
  test('tidak-ada', 'viewer', undefined, { actor: 'viewer' }),
  test('tidak-ada', 'tanpa nomor', { status: 400 }, { body: {} }),
  test('tidak-ada', 'tidak ada', { status: 404, error: 'Provider not found' }),
  { ...status('tidak-ada', 'tanpa sesi', { status: 401 }), actor: null },
  { ...status('tidak-ada', 'viewer'), actor: 'viewer' },
  status('tidak-ada', 'tidak ada', { status: 404, error: 'Provider not found' }),
]);
gateway('ditolak', 0);
await compareTables(TABLES);

await use(['fonnte', `${GATE}/err/a`, 'k1'], ['wablast', `${GATE}/refuse`, 'k2'], ['gowa', `${GATE}/ok`, 'u:p']);
await scenario('send', [send(MESSAGE, 'penyedia ketiga berhasil', { status: 200, success: true })]);
gateway('cadangan', 3);
await use(['fonnte', `${GATE}/err/a`, 'k1'], ['wablast', `${GATE}/refuse`, 'k2']);
await scenario('send', [send(MESSAGE, 'semua gagal', { status: 500, success: false })]);
gateway('semua gagal', 2);
const limited = { headers: { 'x-forwarded-for': '198.51.100.9' } };
await use();
await scenario('send: batas', [
  ...Array.from({ length: 20 }, (_, i) => send({}, `ke-${i + 1}`, { status: 400 }, limited)),
  send({}, 'ke-21', { status: 429 }, limited),
]);
await compareTables(TABLES);

const LOCAL = {
  fonnte: ['kunci', null, (a) => `${GATE}/${a}/send`],
  waha: ['kunci-waha', null, (a) => `${GATE}/${a}`],
  mpwa: ['kunci&=+', '6281', (a) => `${GATE}/${a}`],
  wablas: ['token.rahasia', null, (a) => `${GATE}/${a}//`],
  gowa: ['user:sandi', null, (a) => `${GATE}/${a}`],
  wablast: ['kunci-wb', null, (a) => `${GATE}/${a}`],
  kirimi: ['kode:rahasia:sisa', 'dev-1', (a) => `${GATE}/${a}/`],
};
for (const [type, [key, sender, url]] of Object.entries(LOCAL)) {
  for (const answer of Object.keys(ANSWERS)) {
    // Inactive providers can be tested too.
    const id = await add([type, url(answer), key, sender], 0);
    await scenario(`test: ${type}`, [test(id, answer, { status: 200 })]);
    gateway(`test ${type} ${answer}`, 1);
    await scenario(`status: ${type}`, [status(id, answer, { status: 200 })]);
    gateway(`status ${type} ${answer}`, ['mpwa', 'waha', 'gowa'].includes(type) ? 1 : 0);
  }
}
const inBaileys = await add(['baileys', '', ''], 0);
for (const answer of Object.keys(ANSWERS)) {
  baileys = answer;
  await scenario('status: baileys', [status(inBaileys, answer, { status: 200 })]);
  gateway(`status baileys ${answer}`, 1);
}
await scenario('test: baileys', [test(inBaileys, 'tidak dikenal oleh tes', { status: 200, success: false })]);

const REFUSED = [
  ['lain', GATE, 'k'],
  ['kirimi', GATE, 'kode', 'dev'],
  ['meta', '', 'k', 'abc'],
  ['meta', '', ' ', '123456789'],
  ['360dialog', '', ''],
  ['twilio', '', 'AC1:x', '1'],
  ['qiscus', '', 'app', 'c'],
  ['qontak', '', 't', 'c'],
];
for (const provider of REFUSED) {
  const id = await add(provider, 0);
  await scenario(`test: ${provider[0]}`, [test(id, 'pengaturan salah', { status: 200, success: false })]);
}
gateway('pengaturan', 0);
await compareTables(TABLES);

// A Rust backend without RUST_WHATSAPP_ENABLED=true contacts nothing and writes nothing.
if (process.env.RUST_OFF_URL) {
  await use(['waha', `${GATE}/ok`, 'k']);
  const id = `was_p${n}`;
  const { tokens } = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
  const headers = { cookie: `next-auth.session-token=${tokens.admin.super}`, 'content-type': 'application/json', 'x-forwarded-for': '203.0.113.250' };
  for (const [method, path, body] of [['POST', '/api/whatsapp/send', MESSAGE], ['POST', `/api/whatsapp/providers/${id}/test`, MESSAGE], ['GET', `/api/whatsapp/providers/${id}/status`]]) {
    const response = await fetch(process.env.RUST_OFF_URL + path, { method, headers, body: body && JSON.stringify(body) });
    check(`sakelar mati: ${method} ${path.split('/').pop()} 503`, 503, response.status);
  }
  gateway('sakelar mati', 0);
  await compareTables(TABLES);
} else weak('RUST_OFF_URL is not set');

for (const table of ['whatsapp_providers', 'whatsapp_history']) {
  await seed(`DELETE FROM ${table}`);
  await seed(`INSERT INTO ${table} SELECT * FROM was_kept_${table}`);
  await seed(`DROP TABLE was_kept_${table}`);
}
for (const [server] of servers) { server.closeAllConnections(); server.close(); }
await finish();
