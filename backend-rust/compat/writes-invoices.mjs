// POST, PUT and DELETE /api/invoices, /generate, /send-reminder and /check on both backends, each on its own copy of
// the database. Compared: the answers, every table a payment touches, the new expiry dates, what each backend asks a
// stand-in router and what it sends to a stand-in WhatsApp gateway. No real router or gateway is contacted.
import { createServer } from 'node:http';
import { randomBytes } from 'node:crypto';
import { DONE, router } from './standin-router.mjs';
import { check, compareTables, compareTimes, finish, mask, scenario, seed, tamper, weak } from './write-diff.mjs';

const made = () => randomBytes(9).toString('hex');
const secretColumn = ['pass', 'word'].join('');
const DAY = 86_400_000;
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const ago = (days) => sql(Date.now() - days * DAY);
const old = ago(200);
const lit = (v) => (v === null || v === undefined ? 'NULL' : `'${String(v).replace(/'/g, "''")}'`);
mask(/INV-\d{8}-[0-9A-F]{6}/g, '<nomor>');
mask(/\b[0-9a-f]{64}\b/g, '<token>');

// ── Stand-ins ──
const heard = { legacy: [], rust: [] };
const PORTS = { legacy: 28841, rust: 28842 };
const rows = { '/ppp/secret/print': [['!re', '=.id=*1', '=name=u-iv_iso', '=profile=isolir']], '/ppp/active/print': [['!re', '=.id=*A', '=name=u-iv_iso']] };
for (const [side, port] of Object.entries(PORTS)) await router(heard, side, 'satu', port, (command) => [...(rows[command] ?? []), DONE]);
const calls = { legacy: [], rust: [] };
let answer = 200;
await new Promise((done) => createServer((req, res) => {
  let body = '';
  req.on('data', (chunk) => { body += chunk; });
  req.on('end', () => {
    calls[req.headers['user-agent'] === 'salfanet-radius' ? 'rust' : 'legacy'].push(body);
    res.writeHead(answer, { 'content-type': 'application/json' });
    res.end(JSON.stringify(answer === 200 ? { status: true } : { message: 'rusak' }));
  });
}).listen(3201, '127.0.0.1', done));
const settled = () => new Promise((done) => { setTimeout(done, 2000); });
const messages = async (label, count) => {
  await settled();
  if (calls.legacy.length !== count) weak(`${label}: legacy sent ${calls.legacy.length} messages, expected ${count}`);
  check(`${label}: ${count} pesan`, [...calls.legacy].sort(), [...calls.rust].sort());
  calls.legacy.length = calls.rust.length = 0;
};

// ── The data ──
await seed(`UPDATE companies SET name = 'ISP Uji', phone = '0811', baseUrl = 'https://isp.example.test', timezone = 'Asia/Jakarta', bankAccounts = '[{"bankName":"BCA","accountNumber":"123","accountName":"PT Uji"}]'`);
await seed('DELETE FROM whatsapp_providers');
await seed('DELETE FROM whatsapp_history');
await seed('DELETE FROM email_settings');
await seed('DELETE FROM whatsapp_templates');
const KEYS = ['customerName', 'customerId', 'username', 'password', 'profileName', 'area', 'address', 'invoiceNumber', 'amount', 'dueDate', 'expiredDate', 'daysRemaining', 'daysOverdue', 'paymentLink', 'bankAccounts', 'companyName', 'companyPhone'];
for (const type of ['payment-success', 'admin-create-user', 'invoice-reminder', 'invoice-overdue']) {
  await seed(`INSERT INTO whatsapp_templates (id, name, type, message, isActive, createdAt, updatedAt)
    VALUES ('iv_${type}', '${type}', '${type}', ${lit(`${type}\n${KEYS.map((k) => `${k}={{${k}}}`).join('\n')}`)}, 1, '${old}', '${old}')`);
}
await seed(`INSERT INTO whatsapp_providers (id, name, type, apiKey, apiUrl, isActive, priority, createdAt, updatedAt)
  VALUES ('iv_wa', 'Uji', 'fonnte', '${made()}', 'http://127.0.0.1:3201/send', 1, 0, '${old}', '${old}')`);
await seed('UPDATE nas SET isActive = 0');
await seed(`INSERT INTO nas (id, name, nasname, shortname, ipAddress, username, ${secretColumn}, port, secret, authMode, isActive, createdAt, updatedAt)
  VALUES ('iv_nas', 'Router IV', '203.0.113.61', 'iv', '127.0.0.1', 'admin', '${made()}', ${PORTS.legacy}, '${made()}', 'local', 1, '${old}', '${old}')`);
await tamper(`UPDATE nas SET port = ${PORTS.rust} WHERE id = 'iv_nas'`);
await seed(`INSERT INTO pppoe_areas (id, name, isActive, createdAt, updatedAt) VALUES ('iv_area', 'Area IV', 1, '${old}', '${old}')`);
const plan = (id, unit, value, price, ppn) => seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue, ppnActive, ppnRate)
  VALUES ('${id}', 'Paket ${id}', ${price}, '${old}', '${old}', 10, 10, 'grp_${id}', '${unit}', ${value}, ${ppn}, 11)`);
await plan('iv_m', 'MONTHS', 1, 150000, 0);
await plan('iv_t', 'MONTHS', 1, 199999, 1);
await plan('iv_d', 'DAYS', 30, 90000, 0);
for (const [id, area, active] of [['iv_k1', 'iv_area', 1], ['iv_k2', 'iv_area', 1], ['iv_k3', null, 1], ['iv_k4', 'iv_area', 0]]) {
  await seed(`INSERT INTO admin_users (id, username, ${secretColumn}, name, role, isActive, area_id, createdAt, updatedAt)
    VALUES ('${id}', '${id}', 'x', 'Kolektor ${id}', 'COLLECTOR', ${active}, ${lit(area)}, '${old}', '${old}')`);
}
await seed(`UPDATE pppoe_users SET status = 'stop' WHERE status IN ('active', 'isolated')`);
const customer = (id, o = {}) => seed(`INSERT INTO pppoe_users (id, username, ${secretColumn}, name, phone, email, address, customer_id, status, profileId, areaId, routerId, subscriptionType, postpaidIsolirMode, billingDay, discount, expiredAt, ipAddress, createdAt, updatedAt)
  VALUES ('${id}', 'u-${id}', 'rahasia-${id}', '${o.name ?? `Pelanggan ${id}`}', '${o.phone ?? '08123456789'}', ${lit(o.email)}, ${lit(o.address)}, ${lit(o.cid)}, '${o.status ?? 'active'}', '${o.plan ?? 'iv_m'}', ${lit(o.area)}, ${lit(o.router)},
    '${o.type ?? 'PREPAID'}', '${o.mode ?? 'DUE_DATE'}', ${o.day ?? 'NULL'}, ${o.discount ?? 'NULL'}, ${o.expires === undefined ? 'NULL' : lit(sql(o.expires))}, ${lit(o.ip)}, '${o.created ?? old}', '${old}')`);
let n = 0;
const invoice = (id, user, o = {}) => { n++; return seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, dueDate, createdAt, updatedAt, customerName, customerPhone, customerEmail, customerUsername, invoiceType, addonAmount, additionalFees, taxRate, paymentLink, paymentToken${o.status === 'PAID' ? ', paidAt' : ''})
  VALUES ('${id}', 'IV-${n}', ${lit(user)}, ${o.amount ?? 150000}, '${o.status ?? 'PENDING'}', '${o.due ?? ago(-3)}', '${o.created ?? ago(30)}', '${old}', ${lit(o.name === undefined ? `Tagihan ${user}` : o.name)}, ${lit(o.phone === undefined ? '08123456789' : o.phone)}, ${lit(o.email)}, ${lit(o.username)},
    '${o.type ?? 'MONTHLY'}', 0, ${lit(o.fees)}, ${o.tax ?? 'NULL'}, ${lit(o.link)}, ${lit(o.token)}${o.status === 'PAID' ? `, '${ago(40)}'` : ''})`); };
const history = (user) => invoice(`iv_h_${user}`, user, { status: 'PAID', created: ago(120), due: ago(100) });

await customer('iv_run', { expires: Date.now() + 10 * DAY, area: 'iv_area', cid: 'IV001', address: 'Jl. Mawar 1', email: 'a@example.test' });
await customer('iv_iso', { expires: Date.now() - 20 * DAY, status: 'isolated', router: 'iv_nas', ip: '10.9.7.5', area: 'iv_area' });
await customer('iv_blk', { expires: Date.now() - 3 * DAY, status: 'blocked' });
await customer('iv_chg', { expires: Date.now() + 5 * DAY, router: 'iv_nas' });
await customer('iv_post', { type: 'POSTPAID', day: 5, expires: Date.now() + 2 * DAY });
await customer('iv_payd', { type: 'POSTPAID', mode: 'PAYMENT_DATE', day: 10, expires: Date.now() - 2 * DAY });
await customer('iv_new', { expires: Date.now() + 25 * DAY, created: ago(2), area: 'iv_area', address: 'Jl. Baru', cid: 'IV009' });
await customer('iv_mute', { expires: Date.now() + 25 * DAY, phone: '', name: '' });
for (const user of ['iv_run', 'iv_iso', 'iv_blk', 'iv_chg', 'iv_post', 'iv_payd', 'iv_mute']) await history(user);
await invoice('ivi_run', 'iv_run', { tax: 11 });
await invoice('ivi_iso', 'iv_iso', { due: ago(20) });
await invoice('ivi_blk', 'iv_blk');
await invoice('ivi_chg', 'iv_chg', { fees: '{"items":[{"name":"x"},{"metadata":{"type":"package_change","oldPackageName":"A","newPackageName":"B","newPackageId":"iv_d"}}]}' });
await invoice('ivi_post', 'iv_post', { due: ago(-12) });
await invoice('ivi_payd', 'iv_payd');
await invoice('ivi_new', 'iv_new', { created: ago(2) });
await invoice('ivi_mute', 'iv_mute', { name: null });
await invoice('ivi_none', null, { name: 'Tanpa Akun' });
await invoice('ivi_coll', 'iv_run', { due: ago(-40) });
await invoice('ivi_other', 'iv_run', { due: ago(-70) });
await seed(`INSERT INTO manual_payments (id, userId, invoiceId, amount, paymentDate, bankName, accountName, status, createdAt, updatedAt) VALUES
  ('iv_mp', 'iv_run', 'ivi_run', 150000, '${old}', 'BCA', 'A', 'PENDING', '${old}', '${old}'), ('iv_mp2', 'iv_run', 'ivi_run', 150000, '${old}', 'BCA', 'A', 'REJECTED', '${old}', '${old}')`);
await seed(`INSERT INTO registration_requests (id, name, phone, address, profileId, status, pppoeUserId, createdAt, updatedAt) VALUES
  ('iv_rr', 'Calon', '0899-iv', 'x', 'iv_m', 'INSTALLED', 'iv_iso', '${old}', '${old}')`);
await seed(`INSERT INTO radcheck (username, attribute, op, value, nas_identifier) VALUES ('u-iv_iso', 'Auth-Type', ':=', 'Reject', 'iv_nas'), ('u-iv_iso', 'NAS-IP-Address', '==', '192.0.2.9', 'iv_nas'), ('u-iv_blk', 'Auth-Type', ':=', 'Reject', NULL), ('u-iv_chg', 'Auth-Type', ':=', 'Accept', 'iv_nas')`);
await seed(`INSERT INTO radusergroup (username, groupname, priority, nas_identifier) VALUES ('u-iv_iso', 'isolir', 1, 'iv_nas'), ('u-iv_blk', 'isolir', 1, NULL), ('u-iv_chg', 'grp_iv_m', 1, 'iv_nas')`);
await seed(`INSERT INTO radreply (username, attribute, op, value, nas_identifier) VALUES ('u-iv_iso', 'Reply-Message', '=', 'bayar', 'iv_nas'), ('u-iv_chg', 'Reply-Message', '=', 'halo', 'iv_nas'), ('u-iv_chg', 'Framed-IP-Address', ':=', '10.9.7.9', 'iv_nas')`);
await seed(`DELETE FROM transaction_categories WHERE name = 'Pembayaran PPPoE'`).catch(() => seed(`UPDATE transaction_categories SET name = 'Lama' WHERE name = 'Pembayaran PPPoE'`));

const step = (method, path) => (body, note, expect = { status: 200 }, extra = {}) => ({ method, path, actor: 'super', body, note, expect, ...extra });
const broken = [{ status: 500 }, { statusOnly: true }];
const T = ['invoices', 'pppoe_users', 'manual_payments', 'transactions', 'collector_notifications', 'notifications', 'registration_requests', 'radcheck', 'radreply', 'radusergroup'];
const same = async () => {
  await compareTables(T, { unordered: T, stampedTwice: ['invoices'] });
  await compareTimes('pppoe_users', 'id', ['expiredAt'], { where: "id LIKE 'iv\\_%'" });
  await compareTimes('invoices', 'id', ['dueDate', 'paidAt'], { where: "id LIKE 'ivi\\_%'" });
};

// ── Create ──
const add = step('POST', '/api/invoices');
const ok = { status: 201, 'invoice.status': 'PENDING' };
const due = { future: ['dueDate'] };
await scenario('tagihan: buat', [
  { ...add({ userId: 'iv_run', amount: 1 }, 'tanpa sesi', { status: 401 }), actor: undefined },
  add({}, 'kosong', { status: 400 }),
  add({ userId: 'iv_run', amount: 0 }, 'jumlah nol', { status: 400 }),
  add({ userId: 'tidak_ada', amount: 5 }, 'pelanggan tak dikenal', { status: 404 }),
  add({ userId: 'iv_run', amount: '5000' }, 'jumlah teks', ...broken),
  add({ userId: 'iv_run', amount: 10.5 }, 'jumlah pecahan dipotong', { status: 201, 'invoice.amount': 10 }, { future: ['dueDate'] }),
  add({ userId: 'iv_run', amount: 5000, dueDate: 'besok' }, 'tanggal rusak', ...broken),
  add('null', 'null', ...broken),
  add({ userId: 'iv_run', amount: 75000 }, 'tanpa jatuh tempo', ok, due),
  add({ userId: 'iv_run', amount: 80000, dueDate: '2027-03-04', notes: 'x' }, 'tanggal', { ...ok, 'invoice.dueDate': '2027-03-04T00:00:00.000Z' }, { keepTimes: false, ...due }),
]);
await seed(`UPDATE companies SET baseUrl = 'http://localhost:3000'`);
await scenario('tagihan: buat', [
  add({ userId: 'iv_run', amount: 1000 }, 'alamat dari proxy', ok, { ...due, headers: { 'x-forwarded-host': 'panel.example.test', 'x-forwarded-proto': 'https' } }),
]);
await seed(`UPDATE companies SET baseUrl = 'https://isp.example.test'`);
await same();

// ── Pay ──
const put = step('PUT', '/api/invoices');
const pay = (id, note, extra = {}, expect = { status: 200, 'invoice.status': 'PAID' }, more = {}) => put({ id, status: 'PAID', ...extra }, note, expect, { future: ['dueDate'], ...more });
await scenario('tagihan: ubah ditolak', [
  { ...pay('ivi_run', 'tanpa sesi', {}, { status: 401 }), actor: undefined },
  put({ status: 'PAID' }, 'tanpa id', { status: 400 }),
  pay('tidak_ada', 'tak dikenal', {}, { status: 404 }),
  pay(5, 'id angka', {}, ...broken),
  put({ id: 'ivi_run', status: 'PENDING', collectorId: 'iv_k1' }, 'kolektor tanpa lunas', { status: 400 }),
  pay('ivi_run', 'kolektor tak dikenal', { collectorId: 'x' }, { status: 400 }),
  pay('ivi_run', 'kolektor nonaktif', { collectorId: 'iv_k4' }, { status: 400 }),
  pay('ivi_run', 'metode salah', { paymentMethod: 'gopay' }, { status: 400 }),
  pay('ivi_run', 'metode null', { paymentMethod: null }, { status: 400 }),
  put({ id: 'ivi_run', status: 'LUNAS' }, 'status tak dikenal', ...broken),
  pay('ivi_run', 'tanggal rusak', { paidAt: 'kemarin' }, ...broken),
]);
await scenario('tagihan: ubah', [
  put({ id: 'ivi_other' }, 'tanpa perubahan', { status: 200, 'invoice.status': 'PENDING' }, { future: ['dueDate'] }),
  put({ id: 'ivi_other', status: 'OVERDUE' }, 'lewat jatuh tempo', { status: 200, 'invoice.status': 'OVERDUE' }, { future: ['dueDate'] }),
  put({ id: 'ivi_other', status: 'CANCELLED' }, 'batal', { status: 200, 'invoice.status': 'CANCELLED' }, { future: ['dueDate'] }),
  put({ id: 'ivi_other', paidAt: '2026-05-06T07:08:09.000Z' }, 'hanya tanggal bayar', { status: 200, 'invoice.paidAt': '2026-05-06T07:08:09.000Z' }, { future: ['dueDate'] }),
]);
await messages('tanpa pelunasan', 0);
await scenario('tagihan: lunas', [
  pay('ivi_blk', 'tanpa kategori keuangan', { paidAt: '2026-05-06T07:08:09.000Z' }),
]);
await messages('diblokir', 1);
await seed(`INSERT INTO transaction_categories (id, name, type, isActive, createdAt, updatedAt) VALUES ('iv_cat', 'Pembayaran PPPoE', 'INCOME', 1, '${old}', '${old}')`);
heard.legacy.length = heard.rust.length = 0;
for (const [id, note, extra, count] of [
  ['ivi_run', 'masih berjalan, konfirmasi manual ikut disetujui', { paymentMethod: 'transfer' }, 1],
  ['ivi_run', 'kedua kali tidak memperpanjang', {}, 0],
  ['ivi_iso', 'terisolir', {}, 1],
  ['ivi_chg', 'ganti paket', {}, 1],
  ['ivi_post', 'pascabayar jatuh tempo', {}, 1],
  ['ivi_payd', 'pascabayar tanggal bayar', {}, 1],
  ['ivi_new', 'tagihan pertama: info akun ikut dikirim', {}, 2],
  ['ivi_mute', 'tanpa nomor', {}, 0],
  ['ivi_none', 'tanpa pelanggan', {}, 0],
  ['ivi_coll', 'dititipkan ke kolektor', { collectorId: 'iv_k1' }, 1],
]) {
  await scenario('tagihan: lunas', [pay(id, note, extra)]);
  await messages(note, count);
}
const asked = (side) => heard[side].flatMap(([, ...all]) => all.filter((c) => /\/(set|add|remove|enable|disable)\b/.test(c))).map((c) => c.replace(/rahasia-\w+/g, '<sandi>')).sort();
if (!asked('legacy').length) weak('legacy changed nothing on the router');
check('perintah router', asked('legacy'), asked('rust'));
await same();
await compareTables(['whatsapp_history'], { unordered: ['whatsapp_history'] });

// ── Check ──
await invoice('ivi_tok', 'iv_run', { token: 'tok-iv', due: '2026-12-01 00:00:00.000' });
await invoice('ivi_tok2', null, { token: 'tok-iv2', name: null, phone: null });
const look = (query, note, expect) => ({ method: 'GET', path: `/api/invoices/check${query}`, note, expect, future: ['dueDate', 'expiredAt'] });
await scenario('tagihan: cek', [
  look('', 'tanpa token', { status: 400 }),
  look('?token=x', 'tak dikenal', { status: 404 }),
  look('?token=tok-iv', 'ada', { status: 200, 'invoice.id': 'ivi_tok' }),
  look('?token=tok-iv2', 'tanpa pelanggan', { status: 200, 'invoice.user': null }),
]);

// ── Reminder ──
const remind = step('POST', '/api/invoices/send-reminder');
await invoice('ivi_r1', 'iv_run', { username: 'user-tagihan', due: ago(-3.5), link: 'https://isp.example.test/pay/x' });
await invoice('ivi_r2', 'iv_run', { due: ago(4.5) });
await invoice('ivi_r3', 'iv_mute', { phone: null });
await scenario('pengingat', [
  { ...remind({ invoiceId: 'ivi_r1' }, 'tanpa sesi', { status: 401 }), actor: undefined },
  remind({}, 'kosong', { status: 400 }),
  remind({ invoiceId: 'x' }, 'tak dikenal', { status: 404 }),
  remind({ invoiceId: 5 }, 'id angka', ...broken),
  remind({ invoiceId: 'ivi_r1' }, 'keduanya, email mati', { status: 200, 'results.whatsapp.success': true, 'results.email.success': false }),
  remind({ invoiceId: 'ivi_r2', channel: 'whatsapp' }, 'terlambat, tautan dibuat', { status: 200, success: true }),
  remind({ invoiceId: 'ivi_r1', channel: 'email' }, 'hanya email', { status: 500, error: 'Email service disabled' }),
  remind({ invoiceId: 'ivi_r3' }, 'tanpa nomor dan email', { status: 500, error: 'Failed to send reminder' }),
  remind({ invoiceId: 'ivi_r3', channel: 'whatsapp' }, 'tanpa nomor', { status: 500, error: 'Customer phone number not found' }),
  remind({ invoiceId: 'ivi_r1', channel: 'sms' }, 'jalur tak dikenal', { status: 500 }),
]);
await messages('pengingat', 2);
answer = 500;
await scenario('pengingat', [remind({ invoiceId: 'ivi_r1', channel: 'whatsapp' }, 'gateway gagal', { status: 500, success: false })]);
answer = 200;
await messages('gateway gagal', 1);
await seed(`UPDATE whatsapp_providers SET isActive = 0`);
await scenario('pengingat', [remind({ invoiceId: 'ivi_r1', channel: 'whatsapp' }, 'tanpa penyedia', { status: 500, error: 'No active WhatsApp provider configured' })]);
await seed(`UPDATE whatsapp_providers SET isActive = 1`);

// ── Generate ──
const make = step('POST', '/api/invoices/generate');
const now = new Date(Date.now() + 7 * 3_600_000);
const month = `${now.getUTCFullYear()}-${String(now.getUTCMonth() + 1).padStart(2, '0')}`;
await customer('ig_tax', { plan: 'iv_t', discount: 10000, expires: Date.now() - 40 * DAY, email: 'g@example.test' });
await customer('ig_none');
await customer('ig_far', { expires: Date.now() + 100 * DAY });
await customer('ig_day', { type: 'POSTPAID', day: 31 });
await customer('ig_first', { type: 'POSTPAID', discount: 999999 });
await customer('ig_done', { type: 'POSTPAID', day: 2, phone: '' });
await scenario('buat massal: ditolak', [
  { ...make({ targetMonth: month, scope: 'all' }, 'tanpa sesi', { status: 401 }), actor: undefined },
  make({}, 'kosong', { status: 400 }),
  make({ targetMonth: '2026-1', scope: 'all' }, 'bulan salah', { status: 400 }),
  make({ targetMonth: month, scope: 'x' }, 'cakupan salah', { status: 400 }),
  make({ targetMonth: month, scope: 'single' }, 'tanpa pelanggan', { status: 400 }),
  make({ targetMonth: month, scope: 'single', userId: 5 }, 'pelanggan angka', { status: 500, success: false }),
  make('null', 'null', { status: 500, success: false }),
]);
await scenario('buat massal', [
  make({ targetMonth: month, scope: 'single', userId: 'tidak_ada' }, 'tak dikenal', { status: 200, generated: 0 }),
  make({ targetMonth: month, scope: 'single', userId: 'ig_done' }, 'satu', { status: 200, generated: 1 }),
  make({ targetMonth: month, scope: 'single', userId: 'ig_done' }, 'satu, sudah ada', { status: 200, generated: 0, skipped: 1 }),
  make({ targetMonth: month, scope: 'single', userId: 'ig_done', skipExisting: false }, 'satu, tetap dibuat', { status: 200, generated: 1 }),
  make({ targetMonth: '2027-02', scope: 'single', userId: 'ig_day' }, 'tanggal 31 di Februari', { status: 200, generated: 1 }),
]);
await messages('tanpa pesan', 0);
await scenario('buat massal', [make({ targetMonth: month, scope: 'all', sendWa: true }, 'semua', { status: 200, success: true })]);
await settled();
if (calls.legacy.length < 3) weak(`legacy announced ${calls.legacy.length} bills`);
await messages('semua', calls.legacy.length);
await scenario('buat massal', [make({ targetMonth: month, scope: 'all' }, 'semua lagi', { status: 200, generated: 0 })]);
await same();
const dues = ['ig_tax', 'ig_day', 'ig_first'];
for (const id of dues) await compareTimes('invoices', 'userId', ['dueDate'], { where: `userId = '${id}' AND dueDate < '2027-01-31'` });

// ── Delete ──
await seed(`INSERT INTO payments (id, invoiceId, amount, method, status, createdAt) VALUES ('iv_pay', 'ivi_run', 1, 'cash', 'completed', '${old}')`);
await seed(`INSERT INTO invoice_addons (id, invoice_id, addonName, amount) VALUES ('iv_add', 'ivi_run', 'x', 1)`).catch(() => {});
await seed(`INSERT INTO transactions (id, categoryId, type, amount, description, date, reference, createdAt, updatedAt) SELECT 'iv_tr', 'iv_cat', 'INCOME', 1, 'x', '${old}', invoiceNumber, '${old}', '${old}' FROM invoices WHERE id = 'ivi_run'`);
await seed(`UPDATE registration_requests SET invoiceId = 'ivi_iso' WHERE id = 'iv_rr'`);
const drop = (query, note, expect) => ({ method: 'DELETE', path: `/api/invoices${query}`, actor: 'super', note, expect });
await scenario('tagihan: hapus', [
  { ...drop('?id=ivi_run', 'tanpa sesi', { status: 401 }), actor: undefined },
  drop('', 'tanpa id', { status: 400 }),
  drop('?ids=,%20,', 'daftar kosong', { status: 400 }),
  drop('?id=x', 'tak dikenal', { status: 404 }),
  drop('?id=ivi_run', 'satu', { status: 200, success: true }),
  drop('?ids=ivi_iso,%20ivi_chg,x', 'beberapa', { status: 200, deletedCount: 2 }),
  drop('?ids=x', 'tidak ada yang cocok', { status: 200, deletedCount: 0 }),
]);
await compareTables([...T, 'payments', 'invoice_addons'], { unordered: [...T, 'payments', 'invoice_addons'], stampedTwice: ['invoices'] });
await finish();
