// /api/manual-payments (POST) and /api/manual-payments/:id (GET, PATCH, DELETE) on both backends, each on its own copy
// of the database. Compared: the answers, every table a decision touches, the new expiry dates, what each backend asks a
// stand-in router and sends to a stand-in WhatsApp gateway. No real router or gateway is contacted.
// Meant to differ, and checked here: Rust books an approved transfer as income, and leaves a customer whose bill was
// paid some other way before as they are.
import { createServer } from 'node:http';
import { randomBytes } from 'node:crypto';
import { DONE, router } from './standin-router.mjs';
import { check, compareTables, compareTimes, finish, mask, read, scenario, seed, tamper, weak } from './write-diff.mjs';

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
const PORTS = { legacy: 28861, rust: 28862 };
const rows = { '/ppp/secret/print': [['!re', '=.id=*1', '=name=u-mp_iso', '=profile=isolir']], '/ppp/active/print': [['!re', '=.id=*A', '=name=u-mp_iso']] };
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
const KEYS = ['customerName', 'customerId', 'username', 'password', 'profileName', 'area', 'address', 'customerUsername', 'newExpiredAt', 'invoiceNumber', 'amount', 'rejectionReason', 'dueDate', 'expiredDate', 'daysRemaining', 'daysOverdue', 'paymentLink', 'bankAccounts', 'companyName', 'companyPhone'];
for (const type of ['payment-success', 'admin-create-user', 'manual-payment-approval', 'manual-payment-rejection']) {
  await seed(`INSERT INTO whatsapp_templates (id, name, type, message, isActive, createdAt, updatedAt)
    VALUES ('mp_${type}', '${type}', '${type}', ${lit(`${type}\n${KEYS.map((k) => `${k}={{${k}}}`).join('\n')}`)}, 1, '${old}', '${old}')`);
}
await seed(`INSERT INTO whatsapp_providers (id, name, type, apiKey, apiUrl, isActive, priority, createdAt, updatedAt)
  VALUES ('mp_wa', 'Uji', 'fonnte', '${made()}', 'http://127.0.0.1:3201/send', 1, 0, '${old}', '${old}')`);
await seed('UPDATE nas SET isActive = 0');
await seed(`INSERT INTO nas (id, name, nasname, shortname, ipAddress, username, ${secretColumn}, port, secret, authMode, isActive, createdAt, updatedAt)
  VALUES ('mp_nas', 'Router MP', '203.0.113.63', 'mp', '127.0.0.1', 'admin', '${made()}', ${PORTS.legacy}, '${made()}', 'local', 1, '${old}', '${old}')`);
await tamper(`UPDATE nas SET port = ${PORTS.rust} WHERE id = 'mp_nas'`);
await seed(`INSERT INTO pppoe_areas (id, name, isActive, createdAt, updatedAt) VALUES ('mp_area', 'Area MP', 1, '${old}', '${old}')`);
const plan = (id, unit, value, price, ppn) => seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue, ppnActive, ppnRate)
  VALUES ('${id}', 'Paket ${id}', ${price}, '${old}', '${old}', 10, 10, 'grp_${id}', '${unit}', ${value}, ${ppn}, 11)`);
await plan('mp_m', 'MONTHS', 1, 150000, 0);
await plan('mp_t', 'MONTHS', 1, 199999, 1);
await plan('mp_d', 'DAYS', 30, 90000, 0);
for (const [id, area, active] of [['mp_k1', 'mp_area', 1], ['mp_k2', 'mp_area', 1], ['mp_k3', null, 1], ['mp_k4', 'mp_area', 0]]) {
  await seed(`INSERT INTO admin_users (id, username, ${secretColumn}, name, role, isActive, area_id, createdAt, updatedAt)
    VALUES ('${id}', '${id}', 'x', 'Kolektor ${id}', 'COLLECTOR', ${active}, ${lit(area)}, '${old}', '${old}')`);
}

const customer = (id, o = {}) => seed(`INSERT INTO pppoe_users (id, username, ${secretColumn}, name, phone, address, customer_id, status, profileId, areaId, routerId, subscriptionType, postpaidIsolirMode, billingDay, discount, expiredAt, ipAddress, createdAt, updatedAt)
  VALUES ('${id}', 'u-${id}', 'rahasia-${id}', '${o.name ?? `Pelanggan ${id}`}', '${o.phone ?? '08123456789'}', ${lit(o.address)}, ${lit(o.cid)}, '${o.status ?? 'active'}', ${o.plan === null ? 'NULL' : `'${o.plan ?? 'mp_m'}'`}, ${lit(o.area)}, ${lit(o.router)},
    '${o.type ?? 'PREPAID'}', '${o.mode ?? 'DUE_DATE'}', ${o.day ?? 'NULL'}, ${o.discount ?? 'NULL'}, ${o.expires === undefined ? 'NULL' : lit(sql(o.expires))}, ${lit(o.ip)}, '${o.created ?? old}', '${old}')`);
let n = 0;
const invoice = (user, o = {}) => { n++; return seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, dueDate, createdAt, updatedAt, customerName, invoiceType, addonAmount, paymentToken, additionalFees${o.status === 'PAID' ? ', paidAt' : ''})
  VALUES ('${o.id ?? `mpi_${n}`}', 'MP-${n}', '${user}', ${o.amount ?? 150000}, '${o.status ?? 'PENDING'}', '${o.due ?? ago(-3)}', '${o.created ?? ago(30)}', '${old}', 'Tagihan ${user}', '${o.type ?? 'MONTHLY'}', 0, ${lit(o.token)}, ${lit(o.fees)}${o.status === 'PAID' ? `, '${ago(40)}'` : ''})`); };

const history = (user) => invoice(user, { status: 'PAID', created: ago(120), due: ago(100) });
const transfer = (id, user, bill, o = {}) => seed(`INSERT INTO manual_payments (id, userId, invoiceId, amount, paymentDate, bankName, accountNumber, accountName, receiptImage, status, createdAt, updatedAt)
  VALUES ('${id}', '${user}', '${bill}', ${o.amount ?? '150000.50'}, '${old}', 'BCA', '123', 'Pengirim', '/uploads/x.jpg', '${o.status ?? 'PENDING'}', '${old}', '${old}')`);
const change = (id) => `{"items":[{"metadata":{"type":"package_change","newPackageId":"${id}"}}]}`;
const later = { future: ['expiredAt', 'dueDate'] };

await customer('mp_run', { expires: Date.now() + 10 * DAY, area: 'mp_area', cid: 'MP001', address: 'Jl. Kenanga' });
await history('mp_run'); await invoice('mp_run', { id: 'mpb_run', token: 'tok-mp' });
await customer('mp_iso', { expires: Date.now() - 20 * DAY, status: 'isolated', router: 'mp_nas', area: 'mp_area' });
await history('mp_iso'); await invoice('mp_iso', { id: 'mpb_iso', due: ago(20) });
await seed(`INSERT INTO radcheck (username, attribute, op, value, nas_identifier) VALUES ('u-mp_iso', 'Auth-Type', ':=', 'Reject', 'mp_nas')`);
await seed(`INSERT INTO radusergroup (username, groupname, priority, nas_identifier) VALUES ('u-mp_iso', 'isolir', 1, 'mp_nas')`);
await seed(`INSERT INTO radreply (username, attribute, op, value, nas_identifier) VALUES ('u-mp_iso', 'Reply-Message', '=', 'bayar', 'mp_nas')`);
await customer('mp_chg', { expires: Date.now() + 5 * DAY, router: 'mp_nas', phone: '' });
await history('mp_chg'); await invoice('mp_chg', { id: 'mpb_chg', fees: change('mp_d') });
await customer('mp_gone', { expires: Date.now() + 5 * DAY });
await history('mp_gone'); await invoice('mp_gone', { id: 'mpb_gone', fees: change('mp_tidak_ada') });
await customer('mp_new', { expires: Date.now() + 25 * DAY, created: ago(2) });
await invoice('mp_new', { id: 'mpb_new', created: ago(2) });
await customer('mp_none', { plan: null, expires: Date.now() - 3 * DAY });
await history('mp_none'); await invoice('mp_none', { id: 'mpb_none' });
await customer('mp_dup', { expires: Date.now() - 3 * DAY, status: 'isolated' });
await history('mp_dup'); await invoice('mp_dup', { id: 'mpb_dup', status: 'PAID' });
await seed(`INSERT INTO radusergroup (username, groupname, priority, nas_identifier) VALUES ('u-mp_dup', 'isolir', 1, NULL)`);
await customer('mp_file', { expires: Date.now() + 5 * DAY });
await invoice('mp_file', { id: 'mpb_file' }); await invoice('mp_file', { id: 'mpb_file2' }); await invoice('mp_file', { id: 'mpb_paid', status: 'PAID' });
for (const who of ['run', 'iso', 'chg', 'gone', 'new', 'none', 'dup']) await transfer(`mpt_${who}`, `mp_${who}`, `mpb_${who}`);
await transfer('mpt_no', 'mp_run', 'mpb_run', { amount: '25000' });
await transfer('mpt_no2', 'mp_chg', 'mpb_chg');
await transfer('mpt_old', 'mp_run', 'mpb_run', { status: 'REJECTED' });
await seed(`DELETE FROM transaction_categories WHERE name = 'Pembayaran PPPoE'`).catch(() => seed(`UPDATE transaction_categories SET name = 'Lama MP' WHERE name = 'Pembayaran PPPoE'`));
await seed(`UPDATE companies SET adminPhone = '081200000001'`);
await seed(`UPDATE admin_users SET phone = NULL WHERE role = 'SUPER_ADMIN'`);
await seed(`INSERT INTO admin_users (id, username, ${secretColumn}, name, role, isActive, phone, createdAt, updatedAt) VALUES
  ('mp_a1', 'mp_a1', 'x', 'Admin 1', 'SUPER_ADMIN', 1, ' 081200000001 ', '${old}', '${old}'), ('mp_a2', 'mp_a2', 'x', 'Admin 2', 'SUPER_ADMIN', 1, '0812-0000-0002', '${old}', '${old}'),
  ('mp_a3', 'mp_a3', 'x', 'Admin 3', 'SUPER_ADMIN', 0, '081200000003', '${old}', '${old}'), ('mp_a4', 'mp_a4', 'x', 'Admin 4', 'SUPER_ADMIN', 1, '0812', '${old}', '${old}')`);

const at = (method, id) => ({ method, path: `/api/manual-payments${id ? `/${id}` : ''}`, actor: 'super' });
const T = ['invoices', 'pppoe_users', 'manual_payments', 'payments', 'collector_notifications', 'notifications', 'radcheck', 'radreply', 'radusergroup'];
const same = async () => {
  await compareTables(T, { unordered: T, stampedTwice: ['invoices'] });
  await compareTimes('pppoe_users', 'id', ['expiredAt', 'lastPaymentDate'], { where: "id LIKE 'mp\\_%' AND id <> 'mp_dup'" });
};
const asked = (side) => heard[side].flatMap(([, ...all]) => all.filter((c) => /\/(set|add|remove|enable|disable)\b/.test(c))).map((c) => c.replace(/rahasia-\w+/g, '<sandi>')).sort();
const orders = async (label, some) => {
  await settled();
  if (some !== asked('legacy').length > 0) weak(`${label}: legacy sent ${asked('legacy').length} router changes`);
  check(`${label}: perintah router`, asked('legacy'), asked('rust'));
  heard.legacy.length = heard.rust.length = 0;
};

// The legacy route drops the session of every customer it approves, Rust only of those who were cut off or moved.
const stays = (label) => {
  check(`${label}: Node memutus sesi`, asked('legacy'), ['/ppp/active/remove =.id=*A']);
  check(`${label}: Rust membiarkan sesi`, asked('rust'), []);
  heard.legacy.length = heard.rust.length = 0;
};

// ── Read ──
await scenario('transfer: lihat', [
  { ...at('GET', 'mpt_run'), actor: undefined, note: 'tanpa sesi', expect: { status: 401 } },
  { ...at('GET', 'x'), note: 'tak dikenal', expect: { status: 404 } },
  { ...at('GET', 'mpt_run'), note: 'lengkap', expect: { status: 200, 'data.user.area.id': 'mp_area', 'data.amount': '150000.5' }, drop: ['password'], ...later },
  { ...at('GET', 'mpt_none'), note: 'tanpa paket', expect: { status: 200, 'data.user.profile': null }, drop: ['password'], ...later },
  { ...at('GET', 'mpt_iso'), note: 'dengan router', expect: { status: 200, 'data.user.router.id': 'mp_nas' }, drop: ['password'], ...later },
]);

// ── Submit ──
const file = (body, note, expect, extra = {}) => ({ ...at('POST'), body: typeof body === 'string' ? body : { invoiceId: 'mpb_file', userId: 'mp_file', amount: 150000, bankName: 'BRI', accountName: 'Budi', paymentDate: '2026-12-01', receiptImage: '/uploads/y.jpg', ...body }, note, expect, ...extra });
const failed = [{ status: 500, success: false }];
await scenario('transfer: kirim', [
  { ...file({}, 'tanpa sesi', { status: 401 }), actor: undefined },
  file({ receiptImage: '' }, 'tanpa bukti', { status: 400 }),
  file({ invoiceId: 'x' }, 'tagihan tak dikenal', { status: 404 }),
  file({ invoiceId: 'mpb_paid' }, 'sudah lunas', { status: 400 }),
  file({ invoiceId: 'mpb_run' }, 'sudah ada yang menunggu', { status: 400 }),
  file({ userId: 'x' }, 'pelanggan tak dikenal', ...failed),
  file({ amount: 'abc' }, 'jumlah teks', ...failed),
  file({ paymentDate: 'kemarin' }, 'tanggal rusak', ...failed),
  file({ bankName: 5 }, 'bank angka', ...failed),
  file('null', 'null', ...failed),
]);
await messages('ditolak', 0);
await scenario('transfer: kirim', [file({ amount: '1500.5 rupiah', accountNumber: '', notes: 'lewat ATM' }, 'jumlah berpecahan', { status: 200, 'data.amount': '1500.5' }, { keepTimes: false, ignore: ['paymentDate'] })]);
await messages('jumlah berpecahan', 2);
await scenario('transfer: kirim', [file({ invoiceId: 'mpb_file2', accountNumber: '777' }, 'dengan rekening', { status: 200, success: true }, { ignore: ['paymentDate'] })]);
await messages('dengan rekening', 2);
await same();
await compareTimes('manual_payments', 'invoiceId', ['paymentDate'], { where: "userId = 'mp_file'" });

// ── Decide ──
const decide = (id, body, note, expect = { status: 200, success: true }) => ({ ...at('PATCH', id), body, note, expect });
const yes = { action: 'APPROVE' };
await scenario('transfer: putuskan', [
  { ...decide('mpt_run', yes, 'tanpa sesi', { status: 401 }), actor: undefined },
  decide('mpt_run', {}, 'tanpa tindakan', { status: 400 }),
  decide('mpt_run', { action: 5 }, 'tindakan angka', { status: 400 }),
  decide('mpt_run', { action: 'reject' }, 'tanpa alasan', { status: 400 }),
  decide('mpt_run', { action: 'reject', rejectionReason: 5 }, 'alasan angka', ...failed),
  decide('x', yes, 'tak dikenal', { status: 404 }),
  decide('mpt_old', yes, 'sudah diputuskan', { status: 400 }),
  decide('mpt_run', 'null', 'null', ...failed),
  decide('mpt_gone', yes, 'paket baru sudah dihapus', ...failed),
]);
await messages('belum diputuskan', 0);
await same();
await scenario('transfer: putuskan', [decide('mpt_no', { action: 'reject', rejectionReason: 'Bukti $& buram' }, 'tolak')]);
await messages('tolak', 1);
await scenario('transfer: putuskan', [decide('mpt_no2', { action: 'REJECT', rejectionReason: 'Salah rekening' }, 'tolak tanpa nomor')]);
calls.legacy.length = calls.rust.length = 0;
for (const [id, note, sent, router] of [
  ['mpt_run', 'setuju, pelanggan aktif', 1, null],
  ['mpt_iso', 'setuju, terisolir', 1, true],
  ['mpt_new', 'setuju, tagihan pertama', 2, null],
  ['mpt_none', 'setuju, tanpa paket', 1, false],
]) {
  await scenario('transfer: putuskan', [decide(id, { action: 'approve' }, note)]);
  await messages(note, sent);
  if (router === null) stays(note); else await orders(note, router);
}
await scenario('transfer: putuskan', [
  decide('mpt_chg', yes, 'setuju, ganti paket', { status: 200, packageChanged: true, newProfileId: 'mp_d' }),
  decide('mpt_chg', yes, 'kedua kali', { status: 400 }),
]);
await orders('ganti paket', true);
calls.legacy.length = calls.rust.length = 0;
await same();

// The income, on the Rust side alone.
const income = await read(`SELECT t.reference, t.amount, t.description FROM transactions t JOIN invoices i ON t.reference = CONCAT('INV-', i.invoiceNumber) WHERE i.id LIKE 'mpb\\_%' ORDER BY i.id`);
check('pemasukan: Node tidak mencatat', income.legacy.length, 0);
check('pemasukan: Rust mencatat tiap persetujuan', income.rust.map((r) => r.description).sort(), ['Pembayaran PPPoE - Pelanggan mp_none', 'Pembayaran Paket mp_d - Pelanggan mp_chg', 'Pembayaran Paket mp_m - Pelanggan mp_iso', 'Pembayaran Paket mp_m - Pelanggan mp_new', 'Pembayaran Paket mp_m - Pelanggan mp_run']);

// A bill that was paid before: approved on both sides, but only the legacy side opens RADIUS for a customer who is
// still isolated.
await scenario('transfer: putuskan', [decide('mpt_dup', yes, 'tagihan sudah lunas lebih dulu')]);
await settled();
const group = await read(`SELECT groupname FROM radusergroup WHERE username = 'u-mp_dup'`);
check('sudah lunas: Node membuka RADIUS', group.legacy.map((r) => r.groupname), ['grp_mp_m']);
check('sudah lunas: Rust membiarkan', group.rust.map((r) => r.groupname), ['isolir']);
const state = await read(`SELECT status FROM pppoe_users WHERE id = 'mp_dup'`);
check('sudah lunas: status', state.legacy, state.rust);

// ── Delete ──
await scenario('transfer: hapus', [
  { ...at('DELETE', 'mpt_old'), actor: undefined, note: 'tanpa sesi', expect: { status: 401 } },
  { ...at('DELETE', 'x'), note: 'tak dikenal', expect: { status: 500 } },
  { ...at('DELETE', 'mpt_old'), note: 'ada', expect: { status: 200, success: true } },
]);
await compareTables(['manual_payments'], { unordered: ['manual_payments'] });
await finish();
