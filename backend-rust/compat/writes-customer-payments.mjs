// Payments taken on the customer page: mark-paid, extend and promise of /api/pppoe/users/:id on both backends, each on
// its own copy of the database. Compared: the answers, every table they touch, the new expiry dates, what each backend
// asks a stand-in router and sends to a stand-in WhatsApp gateway. No real router or gateway is contacted.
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
mask(/CAT-\d{8}-\d{6}/g, '<kategori>');

// ── Stand-ins ──
const heard = { legacy: [], rust: [] };
const PORTS = { legacy: 28851, rust: 28852 };
const rows = { '/ppp/secret/print': [['!re', '=.id=*1', '=name=u-cp_iso', '=profile=isolir']], '/ppp/active/print': [['!re', '=.id=*A', '=name=u-cp_iso']] };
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
await seed('UPDATE companies SET isolationNotifyWhatsapp = 0, isolationNotifyEmail = 0');
await seed('DELETE FROM email_settings');
await seed('DELETE FROM whatsapp_templates');
const KEYS = ['customerName', 'customerId', 'username', 'password', 'profileName', 'area', 'address', 'customerUsername', 'newExpiredAt', 'invoiceNumber', 'amount', 'dueDate', 'expiredDate', 'daysRemaining', 'daysOverdue', 'paymentLink', 'bankAccounts', 'companyName', 'companyPhone'];
for (const type of ['payment-success', 'admin-create-user', 'manual-extension']) {
  await seed(`INSERT INTO whatsapp_templates (id, name, type, message, isActive, createdAt, updatedAt)
    VALUES ('cp_${type}', '${type}', '${type}', ${lit(`${type}\n${KEYS.map((k) => `${k}={{${k}}}`).join('\n')}\n{{#profileChanged}}PAKET DIUBAH{{/profileChanged}}.`)}, 1, '${old}', '${old}')`);
}
await seed(`INSERT INTO whatsapp_providers (id, name, type, apiKey, apiUrl, isActive, priority, createdAt, updatedAt)
  VALUES ('cp_wa', 'Uji', 'fonnte', '${made()}', 'http://127.0.0.1:3201/send', 1, 0, '${old}', '${old}')`);
await seed('UPDATE nas SET isActive = 0');
await seed(`INSERT INTO nas (id, name, nasname, shortname, ipAddress, username, ${secretColumn}, port, secret, authMode, isActive, createdAt, updatedAt)
  VALUES ('cp_nas', 'Router CP', '203.0.113.62', 'cp', '127.0.0.1', 'admin', '${made()}', ${PORTS.legacy}, '${made()}', 'local', 1, '${old}', '${old}')`);
await tamper(`UPDATE nas SET port = ${PORTS.rust} WHERE id = 'cp_nas'`);
await seed(`INSERT INTO pppoe_areas (id, name, isActive, createdAt, updatedAt) VALUES ('cp_area', 'Area CP', 1, '${old}', '${old}')`);
const plan = (id, unit, value, price, ppn) => seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue, ppnActive, ppnRate)
  VALUES ('${id}', 'Paket ${id}', ${price}, '${old}', '${old}', 10, 10, 'grp_${id}', '${unit}', ${value}, ${ppn}, 11)`);
await plan('cp_m', 'MONTHS', 1, 150000, 0);
await plan('cp_t', 'MONTHS', 1, 199999, 1);
await plan('cp_d', 'DAYS', 30, 90000, 0);
for (const [id, area, active] of [['cp_k1', 'cp_area', 1], ['cp_k2', 'cp_area', 1], ['cp_k3', null, 1], ['cp_k4', 'cp_area', 0]]) {
  await seed(`INSERT INTO admin_users (id, username, ${secretColumn}, name, role, isActive, area_id, createdAt, updatedAt)
    VALUES ('${id}', '${id}', 'x', 'Kolektor ${id}', 'COLLECTOR', ${active}, ${lit(area)}, '${old}', '${old}')`);
}

const customer = (id, o = {}) => seed(`INSERT INTO pppoe_users (id, username, ${secretColumn}, name, phone, address, customer_id, status, profileId, areaId, routerId, subscriptionType, postpaidIsolirMode, billingDay, discount, expiredAt, ipAddress, createdAt, updatedAt)
  VALUES ('${id}', 'u-${id}', 'rahasia-${id}', '${o.name ?? `Pelanggan ${id}`}', '${o.phone ?? '08123456789'}', ${lit(o.address)}, ${lit(o.cid)}, '${o.status ?? 'active'}', ${o.plan === null ? 'NULL' : `'${o.plan ?? 'cp_m'}'`}, ${lit(o.area)}, ${lit(o.router)},
    '${o.type ?? 'PREPAID'}', '${o.mode ?? 'DUE_DATE'}', ${o.day ?? 'NULL'}, ${o.discount ?? 'NULL'}, ${o.expires === undefined ? 'NULL' : lit(sql(o.expires))}, ${lit(o.ip)}, '${o.created ?? old}', '${old}')`);
let n = 0;
const invoice = (user, o = {}) => { n++; return seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, dueDate, createdAt, updatedAt, customerName, invoiceType, addonAmount, additionalFees${o.status === 'PAID' ? ', paidAt' : ''})
  VALUES ('${o.id ?? `cpi_${n}`}', 'CP-${n}', '${user}', ${o.amount ?? 150000}, '${o.status ?? 'PENDING'}', '${o.due ?? ago(-3)}', '${o.created ?? ago(30)}', '${old}', 'Tagihan ${user}', '${o.type ?? 'MONTHLY'}', 0, ${lit(o.fees)}${o.status === 'PAID' ? `, '${ago(40)}'` : ''})`); };
const history = (user) => invoice(user, { status: 'PAID', created: ago(120), due: ago(100) });
const radius = (id, nas) => Promise.all([
  seed(`INSERT INTO radcheck (username, attribute, op, value, nas_identifier) VALUES ('u-${id}', 'Auth-Type', ':=', 'Reject', ${lit(nas)}), ('u-${id}', 'NAS-IP-Address', '==', '192.0.2.9', ${lit(nas)})`),
  seed(`INSERT INTO radusergroup (username, groupname, priority, nas_identifier) VALUES ('u-${id}', 'isolir', 1, ${lit(nas)})`),
  seed(`INSERT INTO radreply (username, attribute, op, value, nas_identifier) VALUES ('u-${id}', 'Reply-Message', '=', 'bayar', ${lit(nas)}), ('u-${id}', 'Framed-IP-Address', ':=', '10.9.9.9', ${lit(nas)})`),
]);
const change = '{"items":[{"metadata":{"type":"package_upgrade","newPackageId":"cp_d"}}]}';

await customer('cp_one', { expires: Date.now() + 10 * DAY, area: 'cp_area', cid: 'CP001' });
await history('cp_one'); await invoice('cp_one');
await customer('cp_iso', { expires: Date.now() - 20 * DAY, status: 'isolated', router: 'cp_nas', ip: '10.9.8.5', area: 'cp_area' });
await history('cp_iso'); await invoice('cp_iso', { due: ago(40), status: 'OVERDUE' }); await invoice('cp_iso', { due: ago(10), amount: 175000 });
await radius('cp_iso', 'cp_nas');
await customer('cp_chg', { expires: Date.now() + 5 * DAY, router: 'cp_nas' });
await history('cp_chg'); await invoice('cp_chg', { fees: change });
await customer('cp_gone', { expires: Date.now() + 5 * DAY });
await history('cp_gone'); await invoice('cp_gone', { fees: change.replace('cp_d', 'cp_tidak_ada') });
await customer('cp_post', { type: 'POSTPAID', day: 5, expires: Date.now() + 2 * DAY });
await history('cp_post'); await invoice('cp_post', { due: ago(20) }); await invoice('cp_post', { due: ago(-12) });
await customer('cp_new', { expires: Date.now() + 25 * DAY, created: ago(2), area: 'cp_area' });
await invoice('cp_new', { created: ago(2) });
await customer('cp_two', { expires: Date.now() + 25 * DAY, created: ago(2) });
await invoice('cp_two', { created: ago(2) }); await invoice('cp_two', { created: ago(1), due: ago(-30) });
await customer('cp_none', { plan: null, name: '', phone: '', status: 'SUSPENDED' });
await invoice('cp_none');
await customer('cp_paid', { expires: Date.now() + 5 * DAY });
await history('cp_paid');
await seed(`DELETE FROM transaction_categories WHERE name IN ('Pembayaran PPPoE', 'Subscription')`).catch(() => seed(`UPDATE transaction_categories SET name = CONCAT('Lama ', id) WHERE name IN ('Pembayaran PPPoE', 'Subscription')`));

const step = (method, tail) => (id, body, note, expect = { status: 200 }, extra = {}) => ({ method, path: `/api/pppoe/users/${id}/${tail}`, actor: 'super', ...(body === undefined ? {} : { body }), note, expect, ...extra });
const T = ['invoices', 'pppoe_users', 'transactions', 'transaction_categories', 'collector_notifications', 'notifications', 'payment_promises', 'radcheck', 'radreply', 'radusergroup'];
const same = async () => {
  await compareTables(T, { unordered: T, stampedTwice: ['invoices'] });
  await compareTimes('pppoe_users', 'id', ['expiredAt'], { where: "id LIKE 'cp\\_%'" });
};
const asked = (side) => heard[side].flatMap(([, ...all]) => all.filter((c) => /\/(set|add|remove|enable|disable)\b/.test(c))).map((c) => c.replace(/rahasia-\w+/g, '<sandi>')).sort();
const orders = async (label, some) => {
  await settled();
  if (some !== asked('legacy').length > 0) weak(`${label}: legacy sent ${asked('legacy').length} router changes`);
  check(`${label}: perintah router`, asked('legacy'), asked('rust'));
  heard.legacy.length = heard.rust.length = 0;
};

// ── Mark paid ──
const pay = step('POST', 'mark-paid');
await scenario('lunas: ditolak', [
  { ...pay('cp_one', undefined, 'tanpa sesi', { status: 401 }), actor: undefined },
  pay('tidak_ada', undefined, 'tak dikenal', { status: 404 }),
  pay('cp_paid', undefined, 'tanpa tagihan terbuka', { status: 404 }),
]);
for (const [id, note, count, sent, router] of [
  ['cp_one', 'satu tagihan', 1, 1, false],
  ['cp_iso', 'dua tagihan, terisolir', 2, 1, true],
  ['cp_chg', 'ganti paket', 1, 1, true],
  ['cp_gone', 'paket baru sudah dihapus', 1, 1, false],
  ['cp_post', 'pascabayar, dua tagihan', 2, 1, false],
  ['cp_new', 'tagihan pertama', 1, 2, false],
  ['cp_two', 'pelanggan baru, dua tagihan', 2, 1, false],
  ['cp_none', 'tanpa paket dan nomor', 1, 0, false],
]) {
  await scenario('lunas', [pay(id, undefined, note, { status: 200, markedCount: count })]);
  await messages(note, sent);
  await orders(note, router);
}
await scenario('lunas', [pay('cp_one', undefined, 'kedua kali', { status: 404 })]);
await same();

// ── Extend ──
const extend = step('POST', 'extend');
const later = { future: ['expiredAt', 'newExpiredAt'] };
await customer('ce_run', { expires: Date.now() + 10 * DAY, router: 'cp_nas', ip: '10.9.8.6', address: 'Jl. Melati', cid: 'CE001', area: 'cp_area' });
await customer('ce_iso', { expires: Date.now() - 20 * DAY, status: 'isolated', router: 'cp_nas', discount: 10000 });
await radius('ce_iso', 'cp_nas');
await customer('ce_post', { type: 'POSTPAID', day: 5, plan: null, phone: '' });
await customer('ce_payd', { type: 'POSTPAID', mode: 'PAYMENT_DATE', day: 5, status: 'blocked', expires: Date.now() - 2 * DAY, discount: 999999 });
await radius('ce_payd', null);
await scenario('perpanjang: ditolak', [
  { ...extend('ce_run', { profileId: 'cp_m' }, 'tanpa sesi', { status: 401 }), actor: undefined },
  extend('tidak_ada', { profileId: 'cp_m' }, 'tak dikenal', { status: 404 }),
  extend('ce_run', { profileId: 'x' }, 'paket tak dikenal', { status: 404 }),
  extend('ce_run', {}, 'tanpa paket', { status: 500 }, { statusOnly: true }),
  extend('ce_run', 'null', 'null', { status: 500 }, { statusOnly: true }),
]);
for (const [id, profileId, note, sent, router, expect] of [
  ['ce_run', 'cp_m', 'paket sama, tetap online', 1, true, { profileChanged: false, amount: 150000 }],
  ['ce_iso', 'cp_t', 'terisolir, ganti paket berpajak', 1, true, { profileChanged: true, amount: 210899 }],
  ['ce_post', 'cp_d', 'pascabayar tanpa nomor', 0, false, { profileChanged: true }],
  ['ce_payd', 'cp_m', 'diskon melebihi harga', 1, false, { amount: 0 }],
]) {
  await scenario('perpanjang', [extend(id, { profileId }, note, { status: 200, ...expect }, later)]);
  await messages(note, sent);
  await orders(note, router);
}
await same();
await compareTimes('pppoe_users', 'id', ['expiredAt'], { where: "id LIKE 'ce\\_%'" });
await compareTimes('invoices', 'userId', ['dueDate', 'paidAt'], { where: "userId LIKE 'ce\\_%'" });

// ── Promise ──
const dated = (make) => (id, body, note, expect) => make(id, body, note, expect, { future: ['promiseDate'] });
const promise = dated(step('POST', 'promise'));
const cancel = step('DELETE', 'promise');
const list = dated(step('GET', 'promise'));
const when = new Date(Date.now() + 7 * DAY).toISOString();
await customer('cj_run', { expires: Date.now() + 10 * DAY });
await customer('cj_iso', { expires: Date.now() - 20 * DAY, status: 'isolated', router: 'cp_nas', ip: '10.9.8.7' });
await customer('cj_bare', { expires: Date.now() - 20 * DAY, status: 'isolated', plan: null });
await radius('cj_iso', 'cp_nas');
await radius('cj_bare', null);
await invoice('cj_run', { id: 'cj_bill' }); await invoice('cj_iso', { id: 'cj_other' });
await scenario('janji: ditolak', [
  { ...promise('cj_run', { promiseDate: when }, 'tanpa sesi', { status: 401 }), actor: undefined },
  { ...list('cj_run', undefined, 'daftar tanpa sesi', { status: 401 }), actor: undefined },
  { ...cancel('cj_run', undefined, 'batal tanpa sesi', { status: 401 }), actor: undefined },
  promise('tidak_ada', { promiseDate: when }, 'tak dikenal', { status: 404 }),
  list('tidak_ada', undefined, 'daftar tak dikenal', { status: 404 }),
  cancel('tidak_ada', undefined, 'batal tak dikenal', { status: 404 }),
  cancel('cj_run', undefined, 'belum ada janji', { status: 404 }),
  promise('cj_run', {}, 'tanpa tanggal', { status: 400 }),
  promise('cj_run', { promiseDate: 'besok' }, 'tanggal rusak', { status: 400 }),
  promise('cj_run', { promiseDate: '2020-01-01' }, 'tanggal lampau', { status: 400 }),
  promise('cj_run', { promiseDate: when, invoiceId: 'cj_other' }, 'tagihan orang lain', { status: 400 }),
  promise('cj_run', { promiseDate: when, invoiceId: 5 }, 'tagihan angka', { status: 500 }),
  promise('cj_run', { promiseDate: when, notes: 5 }, 'catatan angka', { status: 500 }),
  promise('cj_run', 'null', 'null', { status: 500 }),
]);
await orders('janji ditolak', false);
await scenario('janji', [
  promise('cj_run', { promiseDate: when, notes: '  gajian  ', invoiceId: 'cj_bill', latitude: -6.5, longitude: 107 }, 'pelanggan aktif', { status: 201, 'promise.notes': 'gajian' }),
  promise('cj_run', { promiseDate: when }, 'sudah ada janji', { status: 409 }),
  list('cj_run', undefined, 'daftar', { status: 200, 'promises.length': 1 }),
]);
await orders('pelanggan aktif', false);
await scenario('janji', [promise('cj_iso', { promiseDate: when, latitude: '1' }, 'terisolir dibuka', { status: 201, 'promise.latitude': null })]);
await orders('terisolir dibuka', true);
await scenario('janji', [promise('cj_bare', { promiseDate: when }, 'terisolir tanpa paket', { status: 201 })]);
await same();
await scenario('janji', [cancel('cj_iso', undefined, 'batal, terisolir lagi', { status: 200, success: true })]);
await orders('batal', true);
await scenario('janji', [
  cancel('cj_run', undefined, 'batal tanpa router', { status: 200, success: true }),
  cancel('cj_run', undefined, 'batal kedua kali', { status: 404 }),
  promise('cj_run', { promiseDate: when }, 'janji baru', { status: 201 }),
  list('cj_iso', undefined, 'daftar setelah batal', { status: 200, 'promises.0.status': 'broken' }),
]);
await messages('janji', 0);
await same();
await compareTimes('payment_promises', 'pppoe_user_id', ['promiseDate'], { where: "status = 'active'" });
await finish();
