// POST /api/whatsapp/broadcast on both backends, each on its own copy of the database, with a stand-in for the
// gateways on this machine. Compared: the responses, the requests to the gateway, whatsapp_history and the activity
// log. E-mail channels are refused by the Rust side on purpose and are checked there only. No real message is sent.
import { createServer } from 'node:http';
import { readFileSync } from 'node:fs';
import { check, compareTables, finish, mask, scenario, seed, weak } from './write-diff.mjs';

mask(/Broadcast-\d{13}/g, 'Broadcast-<t>');

const calls = { legacy: [], rust: [] };
const server = createServer((req, res) => {
  let body = '';
  req.on('data', (chunk) => { body += chunk; });
  req.on('end', () => {
    const side = req.headers['user-agent'] === 'salfanet-radius' ? 'rust' : 'legacy';
    calls[side].push({ method: req.method, url: req.url, body: body.replace(/Broadcast-\d{13}/, 'Broadcast-<t>') });
    const mode = req.url.split('/')[1];
    // `some` refuses every number that ends in 2.
    const bad = mode === 'err' || (mode === 'some' && /0002"/.test(body));
    res.writeHead(bad ? 500 : 200, { 'content-type': 'application/json' });
    res.end(JSON.stringify(mode === 'refuse' ? { status: false, success: false, message: 'ditolak' } : { status: true, success: true }));
  });
});
await new Promise((done) => server.listen(3201, '127.0.0.1', done));
const GATE = 'http://127.0.0.1:3201';
const gateway = (label, count) => {
  if (calls.legacy.length !== count) weak(`${label}: legacy made ${calls.legacy.length} gateway calls, expected ${count}`);
  check(`${label}: ${count} gateway calls`, calls.legacy, calls.rust);
  calls.legacy.length = 0;
  calls.rust.length = 0;
};

const lit = (v) => (v === null || v === undefined ? 'NULL' : `'${String(v).replace(/\\/g, '\\\\').replace(/'/g, "''")}'`);
const DAY = 86_400_000;
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const old = sql(Date.now() - 200 * DAY);
const TOUCHED = ['whatsapp_providers', 'whatsapp_history', 'activity_logs', 'companies'];
for (const table of TOUCHED) await seed(`CREATE TABLE wab_kept_${table} AS SELECT * FROM ${table}`);
for (const table of ['whatsapp_providers', 'whatsapp_history', 'activity_logs']) await seed(`DELETE FROM ${table}`);
await seed(`UPDATE companies SET name = 'ISP Uji', phone = '0811', email = 'cs@isp.example.invalid', address = 'Jl. $& 1', timezone = 'Asia/Jakarta',
  bankAccounts = '[{"bankName":"BCA","accountNumber":"123","accountName":"PT Uji"},{"bank":"BRI"}]'`);
await seed(`INSERT INTO pppoe_areas (id, name, isActive, createdAt, updatedAt) VALUES ('wab_area', 'Area WAB', 1, '${old}', '${old}')`);
await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('wab_plan', 'Paket WAB', 150000, '${old}', '${old}', 10, 10, 'grp_wab', 'MONTHS', 1)`);
const customer = (id, o = {}) => seed(`INSERT INTO pppoe_users (id, username, password, name, phone, email, address, customer_id, status, profileId, areaId, expiredAt, createdAt, updatedAt)
  VALUES ('${id}', 'u-${id}', 'pw', ${lit(o.name ?? `Pelanggan ${id}`)}, ${lit(o.phone ?? '08120001')}, ${lit(o.email)}, ${lit(o.address)}, ${lit(o.cid)}, 'active', ${lit(o.plan)}, ${lit(o.area)}, ${lit(o.expired)}, '${old}', '${old}')`);
await customer('wab1', { cid: 'WAB001', address: 'Jl. Mawar 1', plan: 'wab_plan', area: 'wab_area', email: 'satu@example.invalid', expired: '2027-01-15 17:30:00' });
await customer('wab2', { phone: '0812-0002', name: 'Budi $$ $& {{username}}' });
await customer('wab3', { phone: '' });
await customer('wab4', { phone: '08120001' });
let n = 0;
const invoice = (id, user, amount, due, link = null) => seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, invoiceType, dueDate, paymentLink, createdAt, updatedAt, addonAmount)
  VALUES ('${id}', 'WAB-${++n}', '${user}', ${amount}, 'PENDING', 'MONTHLY', '${sql(due)}', ${lit(link)}, '${old}', '${old}', 0)`);
await invoice('wab_i0', 'wab1', 1, Date.now() - 40 * DAY);
await invoice('wab_i1', 'wab1', 1250000, Date.now() + 3.5 * DAY, 'https://pay.example.invalid/a');
await invoice('wab_i2', 'wab2', 99000, Date.now() - 4.5 * DAY);

let p = 0;
const use = async (...list) => {
  await seed(`DELETE FROM whatsapp_providers`);
  for (const [i, [type, url, key, sender]] of list.entries()) {
    await seed(`INSERT INTO whatsapp_providers (id, name, type, apiKey, apiUrl, senderNumber, isActive, priority, createdAt, updatedAt)
      VALUES ('wab_p${++p}', 'P${p}', '${type}', ${lit(key)}, ${lit(url)}, ${lit(sender)}, 1, ${i}, '${old}', '${old}')`);
  }
};
const NAMES = ['customerName', 'name', 'username', 'customerUsername', 'customerId', 'profileName', 'paket', 'price', 'harga', 'phone', 'email', 'address', 'alamat', 'area', 'invoiceNumber', 'amount', 'dueDate', 'daysRemaining', 'daysOverdue', 'paymentLink', 'paymentToken', 'bankAccounts', 'expiredDate', 'companyName', 'namaPerusahaan', 'companyPhone', 'teleponPerusahaan', 'companyEmail', 'companyAddress', 'alamatPerusahaan'];
const ALL = `${NAMES.map((k) => `${k}={{${k}}}`).join('\n')}\n{{CUSTOMERNAME}} {{lain}}`;
const EVERY = ['wab1', 'wab2', 'wab3', 'wab4'];
const step = (body, note, status, extra = {}) => ({ method: 'POST', path: '/api/whatsapp/broadcast', actor: 'super', body, note, expect: status ? { status } : undefined, ...extra });
// The runner fills `{{name}}` in a body itself, so the braces travel as a JSON escape.
const go = (note, message = 'Halo {{name}}', userIds = EVERY) => step(JSON.stringify({ userIds, message }).replace(/\{\{/g, '{\\u007b'), note, 200);

await use(['fonnte', `${GATE}/ok/send`, 'k']);
await scenario('broadcast: ditolak', [
  step({ userIds: EVERY, message: 'x' }, 'tanpa sesi', 401, { actor: null }),
  step({ userIds: EVERY, message: 'x' }, 'viewer', 0, { actor: 'viewer' }),
  step('{', 'JSON rusak', 500, { statusOnly: true }),
  step({}, 'tanpa pelanggan', 400),
  step({ userIds: [], message: 'x' }, 'daftar kosong', 400),
  step({ userIds: EVERY }, 'tanpa pesan', 400),
  step({ userIds: ['tidak-ada'], message: 'x' }, 'tidak ada', 400),
]);
gateway('ditolak', 0);

await scenario('broadcast: isi', [go('semua isian', ALL), go('tanpa nomor saja', 'x', ['wab3']), step({ userIds: EVERY, message: 'x', channel: 'sms' }, 'kanal lain', 200)]);
const [first = { body: '' }] = calls.legacy;
if (!first.body.includes('WAB001') || first.body.includes('{{customerId}}')) weak('isi: the placeholders were not filled');
gateway('isi', 3);
await use(['fonnte', `${GATE}/some/send`, 'k1'], ['wablast', `${GATE}/refuse`, 'k2']);
await scenario('broadcast: sebagian', [go('sebagian gagal')]);
gateway('sebagian', 4);
await use(['kirimi', `${GATE}/ok/`, 'kode:rahasia', 'dev']);
await scenario('broadcast: kirimi', [go('satu pesan per isi', 'Halo {{phone}}'), go('satu pelanggan', 'Halo', ['wab2'])]);
gateway('kirimi', 3);
for (const mode of ['err', 'refuse']) {
  await use(['kirimi', `${GATE}/${mode}`, 'kode:rahasia', 'dev']);
  await scenario('broadcast: kirimi gagal', [go(mode, 'Halo')]);
  gateway(`kirimi ${mode}`, 1);
}
await use(['kirimi', GATE, 'kode', 'dev']);
await scenario('broadcast: kirimi', [go('kunci salah', 'Halo')]);
await use(['kirimi', GATE, 'a:b', '']);
await scenario('broadcast: kirimi', [go('tanpa device', 'Halo')]);
await use();
await scenario('broadcast: penyedia', [go('tanpa penyedia', 'Halo')]);
gateway('pengaturan', 0);
await compareTables(['whatsapp_history', 'activity_logs'], { unordered: ['whatsapp_history'] });

// The Rust side alone: e-mail is refused, and nothing goes out with the switch off.
const { tokens } = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const headers = { cookie: `next-auth.session-token=${tokens.admin.super}`, 'content-type': 'application/json' };
const ask = async (base, extra) => (await fetch(`${base}/api/whatsapp/broadcast`, { method: 'POST', headers, body: JSON.stringify({ userIds: EVERY, message: 'x', ...extra }) })).status;
await use(['fonnte', `${GATE}/ok/send`, 'k']);
for (const channel of ['email', 'both']) check(`kanal ${channel}: 503`, 503, await ask(process.env.RUST_URL || 'http://127.0.0.1:3102', { channel }));
if (process.env.RUST_OFF_URL) check('sakelar mati: 503', 503, await ask(process.env.RUST_OFF_URL, {}));
else weak('RUST_OFF_URL is not set');
gateway('email dan sakelar mati', 0);

await seed(`DELETE FROM invoices WHERE id LIKE 'wab\\_%'`);
await seed(`DELETE FROM pppoe_users WHERE id LIKE 'wab%'`);
await seed(`DELETE FROM pppoe_profiles WHERE id = 'wab_plan'`);
await seed(`DELETE FROM pppoe_areas WHERE id = 'wab_area'`);
for (const table of TOUCHED) {
  await seed(`DELETE FROM ${table}`);
  await seed(`INSERT INTO ${table} SELECT * FROM wab_kept_${table}`);
  await seed(`DROP TABLE wab_kept_${table}`);
}
server.closeAllConnections();
server.close();
await finish();
