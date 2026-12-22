// POST /api/collector/send-invoice on both backends, each on its own copy of the database, with a stand-in for the
// WhatsApp gateways on this machine. Compared: the responses, the requests each backend makes to the gateway (method,
// address, keys, body), the whatsapp_history rows and the payment link left on the invoice.
// The gateways with a fixed address (Meta, 360dialog, Twilio, Qiscus, Qontak, GoKaChat) cannot be pointed here, and
// nothing here calls them: only their refusals of bad settings are compared. The rest is in the Rust unit tests.
// No message reaches a real phone, and no real gateway is contacted.
import { createServer } from 'node:http';
import { readFileSync } from 'node:fs';
import { SignJWT } from 'jose';
import { check, compareTables, compareTimes, finish, mask, scenario, seed, weak } from './write-diff.mjs';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const mint = (id) => new SignJWT({ id, role: 'collector', type: 'admin_user' }).setProtectedHeader({ alg: 'HS256' })
  .setIssuedAt().setExpirationTime('1h').sign(new TextEncoder().encode(fixtures.secrets.portal));
const as = async (id) => `collector-token=${await mint(id)}`;
mask(/\b[0-9a-f]{64}\b/g, '<token>');

// ── The gateway: the first part of the path chooses the answer ──
const ANSWERS = {
  ok: [200, { status: true, success: true, code: 'SUCCESS', message: 'terkirim', data: { id: 'x1', n: 1.5, note: 'é "q"' } }, [{ name: 'default', status: 'WORKING' }]],
  err: [500, { message: 'rusak', error: 'e' }, { message: 'rusak' }],
  err2: [503, { error: 'hanya error' }, {}],
  text: [502, 'Bad gateway', 'Bad gateway'],
  refuse: [200, { status: false, success: false, code: 'FAILED', message: 'ditolak', reason: 'kuota habis' }, [{ name: 'default', status: 'SCAN_QR_CODE' }]],
  bare: [200, { status: false, success: false }, []],
  word: [200, { status: 'error', code: 'X' }, [{ name: 'lain', status: 'WORKING' }]],
};
let baileys = 'ok';
const calls = { legacy: [], rust: [] };
const serve = (choose) => createServer((req, res) => {
  let body = '';
  req.on('data', (chunk) => { body += chunk; });
  req.on('end', () => {
    const side = req.headers['user-agent'] === 'salfanet-radius' ? 'rust' : 'legacy';
    calls[side].push({ method: req.method, url: req.url, authorization: req.headers.authorization, key: req.headers['x-api-key'], type: req.headers['content-type'], body });
    const [status, answer, sessions] = ANSWERS[choose(req)];
    const out = req.url.endsWith('/api/sessions') ? sessions : answer;
    res.writeHead(status, { 'content-type': 'application/json' });
    res.end(typeof out === 'string' ? out : JSON.stringify(out));
  });
});
const servers = [[serve((req) => req.url.split('/')[1]), 3201], [serve(() => baileys), 4000]];
for (const [server, port] of servers) await new Promise((done) => server.listen(port, '127.0.0.1', done));
const GATE = 'http://127.0.0.1:3201';

const DAY = 86_400_000;
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const old = sql(Date.now() - 200 * DAY);
const PATH = '/api/collector/send-invoice';
const lit = (v) => (v === null || v === undefined ? 'NULL' : `'${String(v).replace(/\\/g, '\\\\').replace(/'/g, "''")}'`);

await seed(`DELETE FROM whatsapp_providers`);
await seed(`DELETE FROM whatsapp_history`);
await seed(`DELETE FROM whatsapp_templates WHERE type IN ('invoice-reminder', 'invoice-overdue')`);
await seed(`UPDATE companies SET name = 'ISP Uji', phone = '0811', baseUrl = 'https://isp.example.invalid', timezone = 'Asia/Jakarta',
  bankAccounts = '[{"bankName":"BCA","accountNumber":"123","accountName":"PT Uji"},{"bank":"BRI"}]'`);
const ALL = ['customerName', 'customerId', 'username', 'profileName', 'area', 'address', 'invoiceNumber', 'amount', 'dueDate', 'daysRemaining', 'daysOverdue', 'paymentLink', 'bankAccounts', 'companyName', 'companyPhone']
  .map((k) => `${k}={{${k}}}`).join('\n');
const template = (type, message, active = 1) => seed(`INSERT INTO whatsapp_templates (id, name, type, message, isActive, createdAt, updatedAt)
  VALUES ('ws_${type}', '${type}', '${type}', ${lit(message)}, ${active}, '${old}', '${old}')`);
await template('invoice-reminder', `PENGINGAT\n${ALL}\n{{customerName}} {{lain}}`);
await template('invoice-overdue', `TERLAMBAT\n${ALL}`);

await seed(`INSERT INTO pppoe_areas (id, name, isActive, createdAt, updatedAt) VALUES ('ws_area', 'Area WS', 1, '${old}', '${old}'), ('ws_area_b', 'Area WS B', 1, '${old}', '${old}')`);
await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('ws_plan', 'Paket WS', 100000, '${old}', '${old}', 10, 10, 'grp_ws', 'MONTHS', 1)`);
for (const [id, area] of [['ws_a', 'ws_area'], ['ws_none', null]]) {
  await seed(`INSERT INTO admin_users (id, username, password, name, role, isActive, area_id, createdAt, updatedAt)
    VALUES ('${id}', '${id}', 'x', 'Kolektor ${id}', 'COLLECTOR', 1, ${lit(area)}, '${old}', '${old}')`);
}
const customer = (id, o = {}) => seed(`INSERT INTO pppoe_users (id, username, password, name, phone, address, customer_id, status, profileId, areaId, createdAt, updatedAt)
  VALUES ('${id}', 'u-${id}', 'pw', ${lit(o.name ?? `Pelanggan ${id}`)}, ${lit(o.phone ?? '0812-3456-789')}, ${lit(o.address)}, ${lit(o.cid)}, 'active', ${lit(o.plan)}, ${lit(o.area ?? 'ws_area')}, '${old}', '${old}')`);
await customer('w1', { cid: 'WS001', address: 'Jl. Mawar 1', plan: 'ws_plan' });
await customer('w2', { name: '', phone: '' });
await customer('w3', { name: 'Budi $& $$ {{amount}}', phone: '+62 811 222' });
await customer('w4', { area: 'ws_area_b' });
await customer('w5', { phone: '' });

let n = 0;
const invoice = (id, user, o = {}) => { n++; return seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, invoiceType, dueDate, paidAt, paymentMethod, paymentLink, customerPhone, customerName, customerUsername, createdAt, updatedAt, addonAmount)
  VALUES ('${id}', 'WASEND-${n}', ${lit(user)}, ${o.amount ?? 1250000}, '${o.status ?? 'PENDING'}', 'MONTHLY', '${sql(o.due ?? Date.now() + 3.5 * DAY)}', ${lit(o.paidAt)}, ${lit(o.method)}, ${lit(o.link)}, ${lit(o.phone)}, ${lit(o.name)}, ${lit(o.username)}, '${old}', '${old}', 0)`); };
await invoice('ws_paid', 'w1', { status: 'PAID', paidAt: '2026-12-05 17:00:00', method: 'cash' });
await invoice('ws_paid_bare', 'w2', { status: 'PAID', phone: '812999', amount: 500 });
await invoice('ws_paid_name', 'w2', { status: 'PAID', phone: '0812999', name: 'Nama Tagihan', method: 'transfer', paidAt: '2026-01-01 00:00:00' });
await invoice('ws_link', 'w1', { link: 'https://pay.example.invalid/abc' });
await invoice('ws_nolink', 'w1');
await invoice('ws_late', 'w1', { due: Date.now() - 4.5 * DAY });
await invoice('ws_late_soon', 'w1', { status: 'OVERDUE', due: Date.now() + 2.5 * DAY });
await invoice('ws_cancelled', 'w1', { status: 'CANCELLED', link: 'x' });
await invoice('ws_bare', 'w2', { phone: '0812999', link: 'x' });
await invoice('ws_bare_names', 'w2', { phone: '0812999', link: 'x', name: 'Nama Tagihan', username: 'user-tagihan' });
await invoice('ws_dollar', 'w3', { link: 'https://pay.example.invalid/$1$&' });
await invoice('ws_fallback', 'w1');
await invoice('ws_notemplate', 'w1');
await invoice('ws_area', 'w4');
await invoice('ws_nophone', 'w5');
await invoice('ws_nouser', null, { phone: '0812' });
await invoice('ws_noprovider', 'w1');
await invoice('ws_off', 'w1');

let p = 0;
// Only these providers are active, in this order.
const use = async (...list) => {
  await seed(`UPDATE whatsapp_providers SET isActive = 0`);
  for (const [i, [type, url, key, sender, extra]] of list.entries()) {
    p++;
    await seed(`INSERT INTO whatsapp_providers (id, name, type, apiKey, apiUrl, senderNumber, templateName, isActive, priority, createdAt, updatedAt)
      VALUES ('ws_p${p}', 'P${p} ${type}', '${type}', ${lit(key)}, ${lit(url)}, ${lit(sender)}, ${lit(extra)}, 1, ${i}, '${old}', '${old}')`);
  }
};
const A = await as('ws_a');
const send = (invoiceId, note, expect, extra = {}) => ({ method: 'POST', path: PATH, cookie: A, body: { invoiceId }, note, expect, ...extra });
const raw = (body, note, expect, extra = {}) => ({ method: 'POST', path: PATH, cookie: A, body, note, expect, ...extra });
const ok = { status: 200, success: true };
const no = (status, error) => ({ status, ...(error ? { error } : {}) });
const TABLES = ['whatsapp_history', 'invoices'];
// What reached the gateway since the last look, the same on both sides and in the expected number.
const gateway = (label, count) => {
  if (calls.legacy.length !== count) weak(`${label}: legacy made ${calls.legacy.length} gateway calls, expected ${count}`);
  check(`${label}: ${count} gateway calls`, calls.legacy, calls.rust);
  calls.legacy.length = 0;
  calls.rust.length = 0;
};

const denied = no(401, 'Unauthorized');
await use();
await scenario('send-invoice: ditolak', [
  send('ws_paid', 'tanpa cookie', denied, { cookie: '' }),
  send('ws_paid', 'token rusak', denied, { cookie: 'collector-token=abc.def.ghi' }),
  send('ws_paid', 'cookie admin', denied, { cookie: `next-auth.session-token=${fixtures.tokens.admin.super}` }),
  send('ws_paid', 'kolektor yang kini finance', denied, { cookie: `collector-token=${fixtures.tokens.collectorRoleChanged}` }),
  raw('{', 'JSON rusak', { status: 500, success: false }, { statusOnly: true }),
  raw('null', 'null', { status: 500, success: false }, { statusOnly: true }),
  raw({ invoiceId: 5 }, 'id angka', { status: 500, success: false }, { statusOnly: true }),
  raw({}, 'kosong', no(400, 'Invoice ID is required')),
  raw({ invoiceId: '' }, 'id kosong', no(400, 'Invoice ID is required')),
  send('nope', 'tidak ada', no(404, 'Invoice tidak ditemukan')),
  send('ws_area', 'area lain', no(403, 'Pelanggan ini bukan di area atau router Anda')),
  send('ws_nouser', 'tanpa pelanggan', no(403)),
  send('ws_paid', 'kolektor tanpa penugasan', no(403), { cookie: await as('ws_none') }),
  send('ws_nophone', 'tanpa nomor', no(400, 'Nomor telepon pelanggan tidak ditemukan')),
  send('ws_noprovider', 'tanpa penyedia', no(400, 'Layanan WhatsApp belum dikonfigurasi. Hubungi admin.')),
]);
gateway('ditolak', 0);
await compareTables(TABLES);

await use(['fonnte', `${GATE}/ok/send`, 'kunci-fonnte']);
await scenario('send-invoice: isi pesan', [
  send('ws_paid', 'lunas', { ...ok, message: 'Bukti pembayaran lunas terkirim ke 0812-3456-789 via WhatsApp' }),
  send('ws_paid_bare', 'lunas, data minim', ok),
  send('ws_paid_name', 'lunas, nama dari tagihan', ok),
  send('ws_link', 'belum lunas, tautan ada', { ...ok, message: 'Pengingat tagihan terkirim ke 0812-3456-789 via WhatsApp' }),
  send('ws_nolink', 'belum lunas, tautan dibuat', ok),
  send('ws_late', 'lewat jatuh tempo', ok),
  send('ws_late_soon', 'OVERDUE, jatuh tempo belum lewat', ok),
  send('ws_cancelled', 'dibatalkan: tetap pengingat', ok),
  send('ws_bare', 'data minim', ok),
  send('ws_bare_names', 'nama dan username dari tagihan', ok),
  send('ws_dollar', 'tanda dolar di isi', ok),
]);
gateway('isi pesan', 11);
await seed(`UPDATE whatsapp_templates SET isActive = 0 WHERE type = 'invoice-overdue'`);
await seed(`UPDATE invoices SET dueDate = '${sql(Date.now() - 1.5 * DAY)}' WHERE id = 'ws_fallback'`);
await scenario('send-invoice: templat', [send('ws_fallback', 'templat terlambat mati: pakai pengingat', ok)]);
await seed(`UPDATE whatsapp_templates SET isActive = 0 WHERE type = 'invoice-reminder'`);
await scenario('send-invoice: templat', [send('ws_notemplate', 'tanpa templat', no(400, 'Template pengingat tagihan belum aktif. Hubungi admin.'))]);
gateway('templat', 1);
await compareTables(TABLES);
await compareTimes('invoices', 'id', ['updatedAt'], { where: "id LIKE 'ws\\_%'" });

// Every gateway whose address the admin sets, with every kind of answer. The receipt writes nothing to the invoice.
const LOCAL = {
  fonnte: ['kunci', null, (a) => `${GATE}/${a}/send`, 1],
  waha: ['kunci-waha', null, (a) => `${GATE}/${a}`, 2],
  mpwa: ['kunci&=+ é', '6281', (a) => `${GATE}/${a}`, 1],
  wablas: ['token.rahasia', null, (a) => `${GATE}/${a}//`, 1],
  gowa: ['user:sandi', null, (a) => `${GATE}/${a}`, 1],
  wablast: ['kunci-wb', null, (a) => `${GATE}/${a}/`, 1],
  kirimi: ['kode:rahasia:sisa', 'dev-1', (a) => `${GATE}/${a}/`, 1],
};
for (const [type, [key, sender, url, okCalls]] of Object.entries(LOCAL)) {
  for (const answer of Object.keys(ANSWERS)) {
    await use([type, url(answer), key, sender]);
    // A WAHA session that is not ready stops before the message is sent.
    const count = type === 'waha' && ['refuse', 'bare', 'word'].includes(answer) ? 1 : okCalls;
    await scenario(`send-invoice: ${type}`, [send('ws_paid', answer, answer === 'ok' ? ok : undefined)]);
    gateway(`${type} ${answer}`, count);
  }
}
for (const answer of Object.keys(ANSWERS)) {
  baileys = answer;
  await use(['baileys', '', '']);
  await scenario('send-invoice: baileys', [send('ws_paid', answer, answer === 'ok' ? ok : undefined)]);
  gateway(`baileys ${answer}`, 1);
}
await compareTables(TABLES);

const failedWith = (text) => ({ status: 500, success: false, error: `All WhatsApp providers failed. Last error: ${text}` });
const lone = async (note, provider, expect, calls_ = 0) => {
  await use(provider);
  await scenario('send-invoice: pengaturan', [send('ws_paid', note, expect)]);
  gateway(note, calls_);
};
await lone('gowa tanpa kunci', ['gowa', `${GATE}/ok`, ''], ok, 1);
await lone('wablast tanpa kunci', ['wablast', `${GATE}/ok`, ''], ok, 1);
await lone('kirimi kunci salah', ['kirimi', GATE, 'kode', 'dev'], failedWith('Kirimi.id API Key harus format "user_code:secret"'));
await lone('kirimi tanpa device', ['kirimi', GATE, 'a:b'], failedWith('Kirimi.id membutuhkan Device ID (isi di field Sender Number)'));
await lone('mpwa alamat salah', ['mpwa', 'bukan-alamat', 'k'], failedWith('Invalid URL'));
await lone('penyedia mati', ['fonnte', 'http://127.0.0.1:3299/x', 'k'], failedWith('fetch failed'));
await lone('jenis tidak dikenal', ['lain', GATE, 'k'], failedWith('Unsupported provider type: lain'));
await lone('meta tanpa phone id', ['meta', '', 'k', 'abc'], failedWith('Meta Cloud API membutuhkan Phone Number ID (angka) di kolom Nomor Pengirim.'));
await lone('meta tanpa token', ['meta', '', ' ', '123456789'], failedWith('Meta Cloud API membutuhkan access token.'));
await lone('360dialog tanpa kunci', ['360dialog', '', ''], failedWith('360dialog membutuhkan API key.'));
await lone('twilio kunci salah', ['twilio', '', 'AC1:x', '1'], failedWith('Twilio: API Key harus berformat "AccountSid:AuthToken" (AccountSid diawali AC).'));
await lone('twilio tanpa pengirim', ['twilio', '', `AC${'0'.repeat(32)}:x`, '+'], failedWith('Twilio membutuhkan nomor pengirim WhatsApp (mis. +14155238886).'));
await lone('qiscus kunci salah', ['qiscus', '', 'app', 'c'], failedWith('Qiscus: API Key harus berformat "AppID:SecretKey".'));
await lone('qiscus tanpa channel', ['qiscus', '', 'app:s', 'a b'], failedWith('Qiscus membutuhkan Channel ID di kolom Nomor Pengirim.'));
await lone('qontak tanpa templat', ['qontak', '', 't', 'c'], failedWith('Qontak hanya mengirim lewat template. Isi Message Template ID yang sudah disetujui.'));

await use(['fonnte', `${GATE}/err/a`, 'k1'], ['wablast', `${GATE}/refuse`, 'k2'], ['gowa', `${GATE}/ok`, 'u:p'], ['fonnte', `${GATE}/ok/z`, 'k4']);
await scenario('send-invoice: cadangan', [send('ws_paid', 'penyedia ketiga berhasil, keempat tidak dipakai', ok)]);
gateway('cadangan', 3);
await use(['fonnte', `${GATE}/err/a`, 'k1'], ['wablast', `${GATE}/refuse`, 'k2']);
await scenario('send-invoice: cadangan', [send('ws_paid', 'semua gagal', failedWith('WABlast error: ditolak'))]);
gateway('semua gagal', 2);
await compareTables(TABLES);

// A Rust backend without RUST_WHATSAPP_ENABLED=true sends nothing and writes nothing.
if (process.env.RUST_OFF_URL) {
  await use(['fonnte', `${GATE}/ok/send`, 'k']);
  const response = await fetch(process.env.RUST_OFF_URL + PATH, { method: 'POST', headers: { cookie: A, 'content-type': 'application/json' }, body: JSON.stringify({ invoiceId: 'ws_off' }) });
  check('sakelar mati: 503', 503, response.status);
  gateway('sakelar mati', 0);
  await compareTables(TABLES);
} else weak('RUST_OFF_URL is not set');

for (const [server] of servers) { server.closeAllConnections(); server.close(); }
await finish();
