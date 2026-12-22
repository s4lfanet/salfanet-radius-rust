// What a signed-in customer reads, on both backends, each on its own copy of the database: profile, packages,
// invoices, payment-history, usage, app-notices, referral/rewards, and the auto-renewal switch.
// Node runs with TZ=Asia/Jakarta; the traffic rows sit on both sides of the month's edge in Jakarta.
import { compareTables, finish, scenario, seed } from './write-diff.mjs';

const DAY = 86_400_000;
const WIB = 7 * 3_600_000;
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const old = sql(Date.now() - 200 * DAY);
const later = sql(Date.now() + DAY);
const lit = (v) => (v === null || v === undefined ? 'NULL' : `'${typeof v === 'object' ? JSON.stringify(v) : v}'`);

await seed(`UPDATE companies SET timezone = 'Asia/Jakarta'`);
const plan = (id, o) => seed(`INSERT INTO pppoe_profiles (id, name, price, ppnActive, ppnRate, description, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('${id}', 'Paket ${id}', ${o.price}, ${o.tax ?? 0}, ${o.rate ?? 11}, ${lit(o.about)}, '${old}', '${old}', 20, 10, 'grp_${id}', 'MONTHS', 1)`);
await plan('cr_tax', { price: 155555, tax: 1, about: 'Paket rumah' });
await plan('cr_free', { price: 100050, tax: 1, rate: 0 });
await plan('cr_plain', { price: 99999 });
const customer = (id, o = {}) => seed(`INSERT INTO pppoe_users (id, username, password, name, phone, email, customer_id, status, profileId, expiredAt, balance, createdAt, updatedAt)
  VALUES ('${id}', 'u-${id}', 'pw', '${o.name ?? `Pelanggan ${id}`}', '${o.phone ?? `0800${id}`}', ${lit(o.email)}, ${lit(o.cid)}, 'active', ${lit(o.plan)}, ${lit(o.expires)}, ${o.balance ?? 0}, '${old}', '${old}')`);
await customer('cr_1', { plan: 'cr_tax', email: 'a@example.invalid', cid: 'CR001', expires: '2026-12-31 16:59:59.999', balance: 7500 });
await customer('cr_2', { name: '', plan: 'cr_free' });
await customer('cr_3', { plan: 'cr_plain' });
await customer('cr_4');
const session = (name, user, verified = 1, expires = later) => seed(`INSERT INTO customer_sessions (id, userId, phone, token, verified, expiresAt, createdAt, updatedAt)
  VALUES ('cr_s_${name}', '${user}', '0800', 'baca-${name}', ${verified}, '${expires}', '${old}', '${old}')`);
for (const n of [1, 2, 3, 4]) await session(n, `cr_${n}`);
await session('basi', 'cr_1', 1, old);
await session('belum', 'cr_1', 0);
await session('hantu', 'cr_hilang');

let n = 0;
const invoice = (user, o = {}) => { n++; return seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, invoiceType, dueDate, paidAt, paymentToken, paymentLink, additionalFees, createdAt, updatedAt, addonAmount)
  VALUES ('cr_i${n}', 'CREAD-${n}', '${user}', ${100000 + n}, '${o.status ?? 'PENDING'}', '${o.type ?? 'MONTHLY'}', '${sql(Date.parse('2026-01-01T00:00:00Z') + n * DAY)}', ${lit(o.paid)}, ${lit(o.token)}, ${lit(o.link)}, ${lit(o.fees)}, '${sql(Date.parse('2026-06-01T00:00:00Z') - n * DAY)}', '${old}', 0)`).then(() => `cr_i${n}`); };
const payment = (invoiceId) => seed(`INSERT INTO payments (id, invoiceId, amount, method, status, paidAt, createdAt) VALUES ('p_${invoiceId}', '${invoiceId}', 100000, 'QRIS', 'success', '2026-02-01 00:00:00.123', '${old}')`);
const manual = (id, invoiceId, status, o = {}) => seed(`INSERT INTO manual_payments (id, userId, invoiceId, amount, paymentDate, bankName, accountName, status, rejectionReason, createdAt, updatedAt)
  VALUES ('m_${id}', 'cr_1', '${invoiceId}', 100000, '${old}', '${o.bank ?? 'BCA'}', 'Budi', '${status}', ${lit(o.reason)}, '${o.at ?? old}', '${old}')`);
const paid = { status: 'PAID', paid: '2026-02-01 00:00:00.123' };
await payment(await invoice('cr_1', { ...paid, token: 'tk', link: 'https://x.invalid/pay' }));
await manual('ok', await invoice('cr_1', paid), 'APPROVED');
await invoice('cr_1', paid);
await manual('wait', await invoice('cr_1', paid), 'PENDING');
await manual('no', await invoice('cr_1', { status: 'OVERDUE' }), 'REJECTED', { reason: 'buram', bank: '' });
const twice = await invoice('cr_1');
await manual('t1', twice, 'REJECTED', { reason: 'lama' });
await manual('t2', twice, 'APPROVED', { at: sql(Date.now() - DAY), bank: 'BRI' });
await payment(await invoice('cr_1'));
await invoice('cr_1', { status: 'CANCELLED', type: 'TOPUP' });
await invoice('cr_1', { fees: { items: [{ metadata: { type: 'package_change', newPackageName: 'Cepat' } }] } });
await invoice('cr_1', { fees: { items: [{ description: 'Naik paket', metadata: { type: 'package_change' } }] } });
await invoice('cr_1', { fees: { items: [{ metadata: { type: 'package_change' } }] } });
await invoice('cr_1', { fees: { items: [{ metadata: { type: 'lain' } }] } });
await invoice('cr_1', { fees: [{ name: 'Biaya', amount: 5 }] });
await invoice('cr_2');

const local = new Date(Date.now() + WIB);
const monthStart = Date.UTC(local.getUTCFullYear(), local.getUTCMonth(), 1) - WIB;
let r = 0;
const acct = (user, start, stop, up, down) => { r++; return seed(`INSERT INTO radacct (acctsessionid, acctuniqueid, username, nasipaddress, acctstarttime, acctstoptime, acctinputoctets, acctoutputoctets, calledstationid, callingstationid, acctterminatecause, framedipaddress)
  VALUES ('cr${r}', 'cr-uniq-${r}', 'u-${user}', '192.0.2.1', ${start === null ? 'NULL' : `'${sql(start)}'`}, ${stop === null ? 'NULL' : `'${sql(stop)}'`}, ${up}, ${down}, '', '', '', '')`); };
await acct('cr_1', monthStart - 1000, monthStart + 5000, 1, 10);
await acct('cr_1', monthStart, null, 5_000_000_000, 90_000_000_000);
await acct('cr_1', monthStart + 1000, Date.now() - 60_000, 'NULL', 7);
await acct('cr_1', null, Date.now() - 120_000, 3, 3);
await acct('cr_1', Date.now() - 40 * DAY, Date.now() - 31 * DAY, 100, 100);
await acct('cr_1', Date.now() - 40 * DAY, Date.now() - 29 * DAY, 200, 200);
for (let i = 0; i < 52; i++) await acct('cr_2', Date.now() - 20 * DAY, Date.now() - 10 * DAY + (i % 26) * 60_000, i, 1000 + i);

const notice = (id, user, at, url) => seed(`INSERT INTO customer_app_notices (id, userId, title, body, url, createdAt) VALUES ('cr_n${id}', '${user}', 'Judul ${id}', 'Isi ${id}', ${lit(url)}, '${sql(at)}')`);
await notice('lama', 'cr_1', Date.now() - 7.1 * DAY);
for (let i = 0; i < 32; i++) await notice(i, 'cr_1', Date.now() - i * 3_600_000, i % 2 ? '/customer/x' : null);
await notice('lain', 'cr_2', Date.now() - DAY);
for (let i = 0; i < 5; i++) await seed(`INSERT INTO referral_rewards (id, referrerId, referredId, amount, status, type, creditedAt, createdAt, updatedAt)
  VALUES ('cr_r${i}', 'cr_1', 'cr_${2 + (i % 3)}', ${1000 * i}, '${i % 2 ? 'CREDITED' : 'PENDING'}', 'FIRST_PAYMENT', ${i % 2 ? `'${old}'` : 'NULL'}, '${sql(Date.now() - (i + 1) * DAY)}', '${old}')`);

const SKIP = ['expiredAt', 'dueDate', 'end'];
const get = (path, note, expect, who = 'Bearer baca-1', more = {}) => ({ method: 'GET', path: `/api/customer/${path}`, authorization: who, note, expect: { status: 200, ...expect }, future: SKIP, ...more });
const broken = (path, note) => get(path, note, { status: 500 }, 'Bearer baca-1', { statusOnly: true });

const ERROR = { signed: ['invoices', 'referral/rewards'], known: ['packages', 'payment-history', 'app-notices'] };
await scenario('akses', [
  ...ERROR.signed.flatMap((p) => [get(p, 'tanpa token', { status: 401, error: 'Unauthorized' }, ''), get(p, 'token salah', { status: 401, error: 'Invalid or expired token' }, 'Bearer salah'), get(p, 'kedaluwarsa', { status: 401 }, 'Bearer baca-basi')]),
  ...ERROR.known.flatMap((p) => [get(p, 'tanpa token', { status: 401, error: 'Unauthorized' }, ''), get(p, 'belum terverifikasi', { status: 401, error: 'Unauthorized' }, 'Bearer baca-belum')]),
  ...['profile', 'usage'].flatMap((p) => [get(p, 'tanpa token', { status: 401, message: 'Unauthorized' }, ''), get(p, 'token salah', { status: 401, message: 'Invalid or expired token' }, 'Bearer salah'), get(p, 'pelanggan dihapus', { status: 404, message: 'User not found' }, 'Bearer baca-hantu')]),
  get('packages', 'pelanggan dihapus', { status: 401 }, 'Bearer baca-hantu'), get('payment-history', 'pelanggan dihapus', { status: 401 }, 'Bearer baca-hantu'),
  get('invoices', 'pelanggan dihapus: kosong', { 'data.pagination.total': 0 }, 'Bearer baca-hantu'), get('app-notices', 'pelanggan dihapus: kosong', {}, 'Bearer baca-hantu'),
]);
await scenario('profil dan paket', [
  get('profile', 'lengkap', { 'user.price': 155555 }), get('profile', 'nama kosong', { 'user.name': 'u-cr_2' }, 'Bearer baca-2'), get('profile', 'tanpa paket', { 'user.profileName': 'Unknown' }, 'Bearer baca-4'),
  { method: 'PATCH', path: '/api/customer/profile', body: {}, note: 'ubah profil ditolak, tanpa token', expect: { status: 403 } },
  get('packages', 'dengan PPN', { 'packages.0.displayPrice': 172666 }), get('packages', 'PPN 0%', { 'packages.0.displayPrice': 100050 }, 'Bearer baca-2'),
  get('packages', 'tanpa PPN', { 'packages.0.ppnRate': 0 }, 'Bearer baca-3'), get('packages', 'tanpa paket', { 'packages.length': 0 }, 'Bearer baca-4'),
]);
await scenario('tagihan', [
  get('invoices', 'bawaan', { 'data.pagination.total': 13, 'data.pagination.totalPages': 2, 'data.invoices.length': 10 }),
  get('invoices?page=2', 'halaman 2', { 'data.invoices.length': 3 }), get('invoices?page=9', 'lewat akhir', { 'data.invoices.length': 0 }),
  get('invoices?limit=100', 'semua', { 'data.invoices.length': 13, 'data.invoices.12.paymentSource': 'gateway', 'data.invoices.11.paymentSource': 'manual', 'data.invoices.10.paymentSource': 'admin', 'data.invoices.9.paymentSource': null }),
  get('invoices?limit=5abc&page=1.9', 'angka berekor', { 'data.pagination.limit': 5 }), get('invoices?limit=0', 'limit 0', { 'data.pagination.totalPages': null }),
  get('invoices?limit=-3', 'limit negatif: tiga terakhir', { 'data.invoices.length': 3, 'data.pagination.totalPages': -4 }), get('invoices?limit=-3&page=0', 'limit negatif, halaman 0', { 'data.invoices.length': 3 }),
  get('invoices?page=&limit=', 'kosong', { 'data.pagination.limit': 10 }),
  ...['paid', 'unpaid', 'pending', 'OVERDUE', 'cancelled'].map((s) => get(`invoices?limit=50&status=${s}`, s)), get('invoices?status=', 'status kosong', { 'data.pagination.total': 13 }),
  broken('invoices?status=lain', 'status asing'), broken('invoices?page=0', 'halaman 0'), broken('invoices?page=x', 'halaman huruf'), broken('invoices?limit=x', 'limit huruf'), broken('invoices?limit=-3&page=2', 'limit negatif, halaman 2'),
  get('invoices', 'pelanggan lain', { 'data.pagination.total': 1 }, 'Bearer baca-2'), get('invoices', 'tanpa tagihan', { 'data.pagination.totalPages': 0 }, 'Bearer baca-4'),
  get('payment-history', 'lengkap', { 'payments.length': 13, 'payments.3.paymentSource': 'manual', 'payments.8.packageChangeDescription': 'Ganti Paket ke Cepat', 'payments.9.packageChangeDescription': 'Naik paket', 'payments.11.isPackageChange': false }),
  get('payment-history', 'tanpa tagihan', { 'payments.length': 0 }, 'Bearer baca-4'),
]);
await scenario('pemakaian', [
  get('usage', 'bulan ini, batas WIB', { 'data.upload': 5_000_000_000, 'data.download': 90_000_000_007, 'data.period.start': new Date(monthStart).toISOString() }),
  get('usage', 'tanpa pemakaian', { 'data.total': 0 }, 'Bearer baca-4'), get('usage?history=lain', 'riwayat asing: bulan ini', { 'data.total': 95_000_000_007 }),
  get('usage?history=sessions', 'riwayat sesi', { 'data.hasMore': false }), get('usage?history=sessions', 'lebih dari 50', { 'data.sessions.length': 50, 'data.hasMore': true }, 'Bearer baca-2'),
  get('usage?history=sessions', 'riwayat kosong', { 'data.sessions.length': 0 }, 'Bearer baca-4'),
]);
await scenario('pesan dan referral', [
  get('app-notices', '30 terbaru', { 'notices.length': 30 }), get('app-notices', 'satu', { 'notices.length': 1 }, 'Bearer baca-2'),
  get('referral/rewards', 'semua', { 'rewards.length': 5, 'pagination.totalPages': 1 }), get('referral/rewards?limit=2&page=2', 'halaman 2', { 'rewards.length': 2, 'pagination.totalPages': 3 }),
  get('referral/rewards?limit=-2', 'limit negatif', { 'rewards.length': 2 }), get('referral/rewards', 'kosong', { 'rewards.length': 0 }, 'Bearer baca-2'), broken('referral/rewards?page=-1', 'halaman negatif'),
]);
const post = (path, body, note, expect, who = 'Bearer baca-1', more = {}) => ({ method: 'POST', path: `/api/customer/${path}`, authorization: who, body, note, expect, ...more });
await scenario('perpanjang otomatis dan tanda baca', [
  post('auto-renewal', { enabled: true }, 'tanpa token', { status: 401, error: 'Unauthorized' }, ''), post('auto-renewal', { enabled: true }, 'token salah', { status: 401 }, 'Bearer salah'),
  post('auto-renewal', '{', 'JSON rusak', { status: 500 }, 'Bearer baca-1', { statusOnly: true }), post('auto-renewal', 'null', 'null', { status: 500 }, 'Bearer baca-1', { statusOnly: true }),
  ...[{}, { enabled: 1 }, { enabled: 'true' }, { enabled: null }].map((b) => post('auto-renewal', b, JSON.stringify(b), { status: 400, error: 'Invalid data' })),
  post('auto-renewal', { enabled: true }, 'nyala', { status: 200, autoRenewal: true }), post('auto-renewal', { enabled: true }, 'nyala lagi', { status: 200 }),
  post('auto-renewal', { enabled: false }, 'mati', { status: 200, message: 'Auto-renewal dinonaktifkan' }, 'Bearer baca-2'), post('auto-renewal', { enabled: true }, 'pelanggan dihapus', { status: 500 }, 'Bearer baca-hantu', { statusOnly: true }),
  post('notifications/x/read', undefined, 'tandai dibaca', { status: 200, success: true }), post('notifications/x/read', undefined, 'tanpa token', { status: 401 }, ''), post('notifications/x/read', undefined, 'pelanggan dihapus', { status: 401 }, 'Bearer baca-hantu'),
]);
await compareTables(['pppoe_users']);
await finish();
