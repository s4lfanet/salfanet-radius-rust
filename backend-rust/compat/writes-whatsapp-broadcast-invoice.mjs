// POST /api/whatsapp/broadcast-invoice on both backends, each on its own copy of the database, with a stand-in for
// the gateways on this machine. Compared on the `whatsapp` channel: responses, requests to the gateway, payment links,
// whatsapp_history and the activity log. The Rust side has no e-mail sender, so `email` and `both` are checked there
// only. No real message is sent.
import { createServer } from 'node:http';
import { readFileSync } from 'node:fs';
import { check, compareTables, finish, mask, scenario, seed, weak } from './write-diff.mjs';

mask(/\b[0-9a-f]{64}\b/g, '<token>');
const timeless = (text) => text.replace(/[0-9a-f]{64}/g, '<token>');

const calls = { legacy: [], rust: [] };
const server = createServer((req, res) => {
  let body = '';
  req.on('data', (chunk) => { body += chunk; });
  req.on('end', () => {
    const side = req.headers['user-agent'] === 'salfanet-radius' ? 'rust' : 'legacy';
    calls[side].push({ method: req.method, url: req.url, body: timeless(body) });
    // `some` refuses one number.
    const bad = req.url.startsWith('/some') && /0002"/.test(body);
    res.writeHead(bad ? 500 : 200, { 'content-type': 'application/json' });
    res.end(JSON.stringify({ status: true, success: true }));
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
const TOUCHED = ['whatsapp_providers', 'whatsapp_history', 'whatsapp_templates', 'activity_logs', 'companies'];
for (const table of TOUCHED) await seed(`CREATE TABLE wabi_kept_${table} AS SELECT * FROM ${table}`);
for (const table of ['whatsapp_providers', 'whatsapp_history', 'activity_logs']) await seed(`DELETE FROM ${table}`);
await seed(`DELETE FROM whatsapp_templates WHERE type IN ('invoice-reminder', 'invoice-overdue')`);
await seed(`UPDATE companies SET name = 'ISP Uji', phone = '0811', email = NULL, baseUrl = 'https://isp.example.invalid', timezone = 'Asia/Jakarta',
  bankAccounts = '[{"bankName":"BCA","accountNumber":"123","accountName":"PT Uji"}]'`);
await seed(`INSERT INTO whatsapp_providers (id, name, type, apiKey, apiUrl, isActive, priority, createdAt, updatedAt)
  VALUES ('wabi_p', 'P', 'fonnte', 'k', '${GATE}/some/send', 1, 0, '${old}', '${old}')`);
await seed(`INSERT INTO pppoe_areas (id, name, isActive, createdAt, updatedAt) VALUES ('wabi_area', 'Area WABI', 1, '${old}', '${old}')`);
await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('wabi_plan', 'Paket WABI', 150000, '${old}', '${old}', 10, 10, 'grp_wabi', 'MONTHS', 1)`);
await seed(`INSERT INTO pppoe_users (id, username, password, name, phone, email, customer_id, status, profileId, areaId, createdAt, updatedAt)
  VALUES ('wabi_u', 'u-wabi', 'pw', 'Pelanggan WABI', '0812', 'wabi@example.invalid', 'WABI001', 'active', 'wabi_plan', 'wabi_area', '${old}', '${old}')`);
let n = 0;
const invoice = (id, o = {}) => seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, invoiceType, dueDate, paymentLink, customerPhone, customerName, customerUsername, createdAt, updatedAt, addonAmount)
  VALUES ('${id}', 'WABI-${++n}', ${lit(o.user)}, ${o.amount ?? 1250000}, 'PENDING', 'MONTHLY', '${sql(o.due ?? Date.now() + 3.5 * DAY)}', ${lit(o.link)}, ${lit(o.phone === undefined ? `0812000${n}` : o.phone)}, ${lit(o.name)}, ${lit(o.username)}, '${old}', '${old}', 0)`);
await invoice('wabi_1', { user: 'wabi_u', name: 'Satu $& $$', link: 'https://pay.example.invalid/a' });
await invoice('wabi_2', { user: 'wabi_u', due: Date.now() - 4.5 * DAY });
await invoice('wabi_3', { username: 'tagihan-saja', amount: 500 });
await invoice('wabi_4', { phone: '' });
await invoice('wabi_5', { phone: '08120001' });
for (const id of [6, 7, 8]) await invoice(`wabi_${id}`);
const EVERY = [1, 2, 3, 4, 5, 6, 7, 8].map((i) => `wabi_${i}`);

const step = (body, note, status, extra = {}) => ({ method: 'POST', path: '/api/whatsapp/broadcast-invoice', actor: 'super', body, note, expect: status ? { status } : undefined, ...extra });
const go = (note, invoiceIds = EVERY) => step({ invoiceIds, channel: 'whatsapp' }, note, 200);
await scenario('broadcast-invoice: ditolak', [
  step({ invoiceIds: EVERY }, 'tanpa sesi', 401, { actor: null }),
  step({ invoiceIds: EVERY }, 'viewer', 0, { actor: 'viewer' }),
  step('{', 'JSON rusak', 500, { statusOnly: true }),
  step({}, 'tanpa tagihan', 400),
  step({ invoiceIds: [] }, 'daftar kosong', 400),
  step({ invoiceIds: ['tidak-ada'] }, 'tidak ada', 400),
]);
gateway('ditolak', 0);

// Without templates the built-in text is used.
await scenario('broadcast-invoice: tanpa templat', [go('teks bawaan', ['wabi_1', 'wabi_3'])]);
gateway('teks bawaan', 2);
const ALL = ['customerName', 'customerId', 'username', 'profileName', 'area', 'invoiceNumber', 'amount', 'dueDate', 'daysRemaining', 'daysOverdue', 'paymentLink', 'bankAccounts', 'companyName', 'companyPhone', 'companyEmail']
  .map((k) => `${k}={{${k}}}`).join('\n');
const template = (type, head) => seed(`INSERT INTO whatsapp_templates (id, name, type, message, isActive, createdAt, updatedAt)
  VALUES ('wabi_${type}', '${type}', '${type}', ${lit(`${head}\n${ALL}\n{{lain}}`)}, 1, '${old}', '${old}')`);
await template('invoice-reminder', 'PENGINGAT');
await scenario('broadcast-invoice: satu templat', [go('terlambat memakai pengingat', ['wabi_2'])]);
gateway('satu templat', 1);
await template('invoice-overdue', 'TERLAMBAT');
await scenario('broadcast-invoice: isi', [go('delapan tagihan, dua jeda')]);
gateway('isi', 7);
await compareTables(['whatsapp_history', 'invoices', 'activity_logs'], { unordered: ['whatsapp_history'] });

// The Rust side alone.
const { tokens } = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const headers = { cookie: `next-auth.session-token=${tokens.admin.super}`, 'content-type': 'application/json' };
const ask = (base, body) => fetch(`${base}/api/whatsapp/broadcast-invoice`, { method: 'POST', headers, body: JSON.stringify(body) });
const RUST = process.env.RUST_URL || 'http://127.0.0.1:3102';
const both = await ask(RUST, { invoiceIds: ['wabi_1', 'wabi_4'] });
const answer = await both.json();
check('tanpa kanal: status', 200, both.status);
check('tanpa kanal: WhatsApp terkirim, email dilewati', [1, 1, 2], [answer.results?.whatsapp?.sent, answer.results?.whatsapp?.skipped, answer.results?.email?.skipped]);
calls.rust.length = 0;
check('kanal email: 503', 503, (await ask(RUST, { invoiceIds: EVERY, channel: 'email' })).status);
if (process.env.RUST_OFF_URL) check('sakelar mati: 503', 503, (await ask(process.env.RUST_OFF_URL, { invoiceIds: EVERY })).status);
else weak('RUST_OFF_URL is not set');
gateway('email dan sakelar mati', 0);

await seed(`DELETE FROM invoices WHERE id LIKE 'wabi\\_%'`);
await seed(`DELETE FROM pppoe_users WHERE id = 'wabi_u'`);
await seed(`DELETE FROM pppoe_profiles WHERE id = 'wabi_plan'`);
await seed(`DELETE FROM pppoe_areas WHERE id = 'wabi_area'`);
for (const table of TOUCHED) {
  await seed(`DELETE FROM ${table}`);
  await seed(`INSERT INTO ${table} SELECT * FROM wabi_kept_${table}`);
  await seed(`DROP TABLE wabi_kept_${table}`);
}
server.closeAllConnections();
server.close();
await finish();
