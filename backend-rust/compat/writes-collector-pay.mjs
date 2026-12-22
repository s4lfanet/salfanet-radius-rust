// POST /api/collector/mark-paid on both backends, each on its own copy of the database.
// Compared: the responses, the invoice, payment, proof, ledger, customer, bell and RADIUS rows left behind, and the
// instants (the new expiry above all) that compareTables leaves out.
// Known gaps: the legacy side also re-enables the router secret, sends the CoA, and sends WhatsApp, push and e-mail;
// Rust does none of it. Nothing here can show those, so nothing here claims them.
import { readFileSync } from 'node:fs';
import { SignJWT } from 'jose';
import { compareTables, compareTimes, finish, scenario, seed } from './write-diff.mjs';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const mint = (id) => new SignJWT({ id, role: 'collector', type: 'admin_user' }).setProtectedHeader({ alg: 'HS256' })
  .setIssuedAt().setExpirationTime('1h').sign(new TextEncoder().encode(fixtures.secrets.portal));
const cookie = async (id) => `collector-token=${await mint(id)}`;

const DAY = 86_400_000;
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const ago = (days) => sql(Date.now() - days * DAY);
const old = ago(200);
const PATH = '/api/collector/mark-paid';

await seed(`INSERT INTO pppoe_areas (id, name, isActive, createdAt, updatedAt) VALUES ('wp_area_a', 'Area WP A', 1, '${old}', '${old}'), ('wp_area_b', 'Area WP B', 1, '${old}', '${old}')`);
const plan = (id, unit, value) => seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('${id}', 'Paket ${id}', 100000, '${old}', '${old}', 10, 10, 'grp_${id}', '${unit}', ${value})`);
await plan('wp_m1', 'MONTHS', 1);
await plan('wp_m3', 'MONTHS', 3);
await plan('wp_d10', 'DAYS', 10);

const collector = (id, area, routers) => seed(`INSERT INTO admin_users (id, username, password, name, role, isActive, area_id, collector_router_ids, createdAt, updatedAt)
  VALUES ('${id}', '${id}', 'x', 'Kolektor ${id}', 'COLLECTOR', 1, ${area ? `'${area}'` : 'NULL'}, ${routers ? `'${JSON.stringify(routers)}'` : 'NULL'}, '${old}', '${old}')`);
await collector('wp_a', 'wp_area_a', null);
await collector('wp_r', null, ['nas_1']);
await collector('wp_ar', 'wp_area_a', ['nas_1']);
await collector('wp_none', null, null);
await collector('wp_b', 'wp_area_b', null);
await collector('wp_empty_area', '', ['nas_2']);

const customer = (id, o = {}) => seed(`INSERT INTO pppoe_users (id, username, password, name, phone, status, profileId, areaId, routerId, subscriptionType, postpaidIsolirMode, billingDay, expiredAt, ipAddress, createdAt, updatedAt)
  VALUES ('${id}', 'u-${id}', 'pw-${id}', 'Pelanggan ${id}', '', '${o.status ?? 'active'}', ${o.profile === null ? 'NULL' : `'${o.profile ?? 'wp_m1'}'`}, ${o.area === null ? 'NULL' : `'${o.area ?? 'wp_area_a'}'`},
  ${o.router ? `'${o.router}'` : 'NULL'}, '${o.type ?? 'PREPAID'}', '${o.mode ?? 'DUE_DATE'}', ${o.billingDay ?? 'NULL'}, ${o.expires === undefined ? 'NULL' : o.expires === null ? 'NULL' : `'${sql(o.expires)}'`},
  ${o.ip ? `'${o.ip}'` : 'NULL'}, '${o.created ?? old}', '${old}')`);
let n = 0;
const invoice = (id, user, o = {}) => {
  n++;
  return seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, dueDate, createdAt, updatedAt, customerName, customerUsername, invoiceType, addonAmount${o.paid ? ', paidAt, paid_by_id, paymentMethod' : ''})
    VALUES ('${id}', 'WP-${n}', ${user ? `'${user}'` : 'NULL'}, ${o.amount ?? 150000}, '${o.paid ? 'PAID' : 'PENDING'}', '${o.due ?? ago(-3)}', '${o.created ?? ago(30)}', '${old}',
      'Pelanggan ${user}', ${user ? `'u-${user}'` : 'NULL'}, '${o.type ?? 'MONTHLY'}', 0${o.paid ? `, '${ago(40)}', 'wp_a', 'cash'` : ''})`);
};
// An earlier paid bill, so that the invoices below are renewals and not a customer's first one.
const history = (user) => invoice(`wp_h_${user}`, user, { paid: true, created: ago(120), due: ago(100) });

// Prepaid, still running: the date is kept and a month added.
await customer('c1', { expires: Date.now() + 10 * DAY });
await history('c1'); await invoice('i_c1', 'c1');
// Prepaid, expired and cut off on the router: counted from today, RADIUS restored for that router, address back.
await customer('c2', { expires: Date.now() - 20 * DAY, status: 'isolated', router: 'nas_1', ip: '10.9.0.5' });
await history('c2'); await invoice('i_c2', 'c2');
await seed(`INSERT INTO radcheck (username, attribute, op, value, nas_identifier) VALUES
  ('u-c2', 'Auth-Type', ':=', 'Reject', 'nas_1'), ('u-c2', 'Auth-Type', ':=', 'Reject', 'nas_2'), ('u-c2', 'NAS-IP-Address', '==', '192.0.2.9', 'nas_1'), ('u-c2', 'Cleartext-Password', ':=', 'old', 'nas_1')`);
await seed(`INSERT INTO radusergroup (username, groupname, priority, nas_identifier) VALUES ('u-c2', 'isolir', 1, 'nas_1'), ('u-c2', 'isolir', 1, 'nas_2')`);
await seed(`INSERT INTO radreply (username, attribute, op, value, nas_identifier) VALUES
  ('u-c2', 'Reply-Message', '=', 'bayar dulu', 'nas_1'), ('u-c2', 'Reply-Message', '=', 'bayar dulu', 'nas_2'), ('u-c2', 'Framed-IP-Address', ':=', '10.9.9.9', 'nas_1')`);
// Cut off without a router: every row of the customer goes, whatever the router.
await customer('c3', { expires: Date.now() - 5 * DAY, status: 'SUSPENDED' });
await history('c3'); await invoice('i_c3', 'c3');
await seed(`INSERT INTO radcheck (username, attribute, op, value, nas_identifier) VALUES ('u-c3', 'Auth-Type', ':=', 'Reject', 'nas_1'), ('u-c3', 'Auth-Type', ':=', 'Reject', NULL)`);
await seed(`INSERT INTO radusergroup (username, groupname, priority, nas_identifier) VALUES ('u-c3', 'isolir', 1, 'nas_1')`);
// Postpaid on the due date: the next billing day, counted from the invoice's due date when it is paid early.
await customer('c4', { type: 'POSTPAID', mode: 'DUE_DATE', billingDay: 5, expires: Date.now() + 2 * DAY });
await history('c4'); await invoice('i_c4', 'c4', { due: ago(-12) });
await customer('c4b', { type: 'POSTPAID', mode: 'DUE_DATE', billingDay: 31, expires: Date.now() - 2 * DAY });
await history('c4b'); await invoice('i_c4b', 'c4b', { due: ago(10) });
await customer('c4c', { type: 'POSTPAID', mode: 'DUE_DATE', billingDay: null, expires: null });
await history('c4c'); await invoice('i_c4c', 'c4c', { due: ago(0) });
// Postpaid on the payment date: counted from today.
await customer('c5', { type: 'POSTPAID', mode: 'PAYMENT_DATE', billingDay: 10, profile: 'wp_m3', expires: Date.now() + 40 * DAY });
await history('c5'); await invoice('i_c5', 'c5');
// First bill raised with the account: the expiry stays as created.
await customer('c6', { expires: Date.now() + 25 * DAY, created: ago(1) });
await invoice('i_c6', 'c6', { created: ago(1) });
await customer('c6b', { expires: Date.now() + 25 * DAY, created: ago(60) });
await invoice('i_c6b', 'c6b', { type: 'INSTALLATION', created: ago(30) });
// A first bill raised long after the account was made is a renewal.
await customer('c6c', { expires: Date.now() + 25 * DAY, created: ago(90) });
await invoice('i_c6c', 'c6c', { created: ago(2) });
// An earlier unpaid bill: not the first.
await customer('c6d', { expires: Date.now() + 25 * DAY, created: ago(1) });
await invoice('i_c6d_old', 'c6d', { created: ago(5) }); await invoice('i_c6d', 'c6d', { created: ago(1) });
// A package counted in days, no package at all, an upper-case status, a transfer.
await customer('c7', { profile: 'wp_d10', expires: Date.now() + 3 * DAY });
await history('c7'); await invoice('i_c7', 'c7');
await customer('c8', { profile: null, expires: Date.now() + 3 * DAY, status: 'Active' });
await history('c8'); await invoice('i_c8', 'c8');
await customer('c9', { expires: Date.now() + 3 * DAY });
await history('c9'); await invoice('i_c9', 'c9'); await invoice('i_c9b', 'c9');
await customer('c9t', { expires: Date.now() + 3 * DAY });
await history('c9t'); await invoice('i_c9t', 'c9t'); await invoice('i_c9u', 'c9t');
// Out of reach of the first collector: another area, another router.
await customer('c10', { area: 'wp_area_b' });
await history('c10'); await invoice('i_c10', 'c10');
await customer('c11', { router: 'nas_2', area: 'wp_area_b' });
await history('c11'); await invoice('i_c11', 'c11');
await customer('c12', { router: 'nas_1', area: null });
await history('c12'); await invoice('i_c12', 'c12');
// A bill with no customer, one already paid, and the ONT task of a customer who pays.
await invoice('i_nouser', null);
await customer('c13', { status: 'isolated', expires: Date.now() - 2 * DAY });
await invoice('i_paid', 'c13', { paid: true });
await customer('c14', { status: 'blocked', expires: Date.now() - 2 * DAY });
await history('c14'); await invoice('i_c14', 'c14');
await seed(`INSERT INTO ont_removal_tasks (id, username, assigned_technician_id, assigned_collector_id, status, reason, created_by_id, createdAt, updatedAt) VALUES
  ('wt_1', 'u-c14', 'tech', 'wp_a', 'PENDING', 'nunggak', 'super', '${old}', '${old}'),
  ('wt_2', 'u-c14', NULL, NULL, 'PENDING', 'nunggak', 'super', '${old}', '${old}'),
  ('wt_3', 'u-c14', 'tech', 'wp_a', 'COMPLETED', 'lama', 'super', '${old}', '${old}'),
  ('wt_4', 'u-c13', NULL, 'wp_a', 'PENDING', 'orang lain', 'super', '${old}', '${old}')`);

const as = async (who) => cookie(who);
const A = await as('wp_a');
const post = (body, note, expect, cookieHeader = A) => ({ method: 'POST', path: PATH, cookie: cookieHeader, body, note, expect });
const pay = (invoiceId, extra = {}, note, expect, who = A) => post({ invoiceId, ...extra }, note, expect, who);
const ok = { status: 200, success: true };
const denied = { status: 401, error: 'Unauthorized' };

await scenario('mark-paid: akses dan isi', [
  post({ invoiceId: 'i_c1' }, 'tanpa cookie', denied, ''),
  post({ invoiceId: 'i_c1' }, 'token rusak', denied, 'collector-token=abc.def.ghi'),
  post({ invoiceId: 'i_c1' }, 'cookie admin', denied, `next-auth.session-token=${fixtures.tokens.admin.super}`),
  post({ invoiceId: 'i_c1' }, 'kolektor yang kini finance', denied, `collector-token=${fixtures.tokens.collectorRoleChanged}`),
  post('{', 'JSON rusak', { status: 500, error: 'Internal server error' }),
  post('null', 'null', { status: 500, error: 'Internal server error' }),
  post({}, 'kosong', { status: 400, error: 'Invoice ID is required' }),
  post('[1]', 'larik', { status: 400, error: 'Invoice ID is required' }),
  post({ invoiceId: '' }, 'id kosong', { status: 400, error: 'Invoice ID is required' }),
  post({ invoiceId: 5 }, 'id angka', { status: 500, error: 'Internal server error' }),
  pay('nope', {}, 'tidak ada', { status: 404, error: 'Invoice tidak ditemukan' }),
  pay('i_paid', {}, 'sudah lunas', { status: 400, error: 'Invoice sudah lunas' }),
  pay('i_nouser', {}, 'tanpa pelanggan', { status: 400, error: 'Invoice tidak terhubung ke pelanggan' }),
  pay('i_c10', {}, 'area lain', { status: 403, error: 'Pelanggan ini bukan di area atau router Anda' }),
  pay('i_c11', {}, 'area dan router lain', { status: 403 }),
  pay('i_c12', {}, 'router di luar area kolektor', { status: 403 }),
  pay('i_c1', {}, 'kolektor tanpa penugasan', { status: 403 }, await as('wp_none')),
  pay('i_c1', {}, 'kolektor area lain', { status: 403 }, await as('wp_b')),
  pay('i_c1', {}, 'kolektor router saja, pelanggan tanpa router', { status: 403 }, await as('wp_r')),
  pay('i_c1', {}, 'area dan router, pelanggan tanpa router', { status: 403 }, await as('wp_ar')),
  pay('i_c1', {}, 'area kosong dan router lain', { status: 403 }, await as('wp_empty_area')),
  pay('i_c1', { paymentMethod: 'transfer' }, 'transfer tanpa bukti', { status: 400, error: 'Bukti transfer wajib diunggah. Jika memakai aplikasi, perbarui ke versi terbaru.' }),
  pay('i_c1', { paymentMethod: 'transfer', collectorProof: '' }, 'transfer, bukti kosong', { status: 400 }),
  pay('i_c1', { paymentMethod: 5 }, 'metode angka', { status: 500, error: 'Internal server error' }),
  pay('i_c1', { paymentMethod: 'x'.repeat(21) }, 'metode terlalu panjang', { status: 500, error: 'Internal server error' }),
  pay('i_c1', { paymentMethod: 'transfer', collectorProof: 7 }, 'bukti angka', { status: 500, error: 'Internal server error' }),
  pay('i_c1', { collectorProof: ['x'] }, 'bukti larik', { status: 500, error: 'Internal server error' }),
]);
const TABLES = ['invoices', 'payments', 'payment_proofs', 'transactions', 'transaction_categories', 'pppoe_users', 'customer_app_notices', 'notifications', 'collector_notifications', 'ont_removal_tasks', 'radcheck', 'radusergroup', 'radreply'];
await compareTables(TABLES);

await scenario('mark-paid: bayar', [
  pay('i_c1', {}, 'tunai, masih berjalan', ok),
  pay('i_c1', {}, 'lagi: sudah lunas', { status: 400, error: 'Invoice sudah lunas' }),
  pay('i_c2', { paymentMethod: 'cash' }, 'kadaluarsa dan terisolir, router nas_1', ok, await as('wp_ar')),
  pay('i_c3', { paymentMethod: 'qris' }, 'ditangguhkan tanpa router; metode lain', ok),
  pay('i_c4', {}, 'pascabayar DUE_DATE, dibayar lebih awal', ok),
  pay('i_c4b', {}, 'pascabayar DUE_DATE, tanggal 31', ok),
  pay('i_c4c', {}, 'pascabayar DUE_DATE, tanpa hari tagih', ok),
  pay('i_c5', {}, 'pascabayar PAYMENT_DATE, 3 bulan', ok),
  pay('i_c6', {}, 'tagihan pertama: tanggal tetap', ok),
  pay('i_c6b', {}, 'tagihan pasang: tanggal tetap', ok),
  pay('i_c6c', {}, 'tagihan lama akun: diperpanjang', ok),
  pay('i_c6d', {}, 'ada tagihan sebelumnya: diperpanjang', ok),
  pay('i_c7', {}, 'paket hari', ok),
  pay('i_c8', {}, 'tanpa paket, status huruf besar', ok),
  pay('i_c9', { paymentMethod: 'transfer', collectorProof: 'data:image/png;base64,AAAA' }, 'transfer dengan bukti', { status: 200, success: true, message: 'Invoice ditandai lunas. Bukti transfer menunggu verifikasi admin.' }),
  pay('i_c9b', { paymentMethod: 'cash', collectorProof: 'data:image/png;base64,BBBB' }, 'tunai dengan bukti disimpan', ok),
  pay('i_c14', {}, 'tugas cabut ONT dibatalkan', ok),
  pay('i_c12', {}, 'kolektor router saja, pelanggan di routernya', ok, await as('wp_r')),
]);
await compareTables(TABLES);
await compareTimes('pppoe_users', 'id', ['expiredAt', 'updatedAt']);
await compareTimes('invoices', 'id', ['paidAt']);
await compareTimes('payments', 'invoiceId', ['paidAt']);
await compareTimes('transactions', 'reference', ['date'], { where: "reference LIKE 'INV-WP-%'" });

// A second transfer for an invoice that already has a pending proof does not add another.
await seed(`INSERT INTO payment_proofs (id, invoice_id, username, amount, proofImage, status, collector_id, createdAt) VALUES ('wpp_1', 'i_c9t', 'u-c9t', 150000, 'old', 'pending', 'wp_a', '${old}')`);
await scenario('mark-paid: bukti yang sudah menunggu', [
  pay('i_c9t', { paymentMethod: 'transfer', collectorProof: 'data:image/png;base64,CCCC' }, 'sudah ada bukti menunggu', ok),
  pay('i_c9u', { paymentMethod: 'transfer', collectorProof: 'data:image/png;base64,DDDD' }, 'bukti pertama untuk tagihan ini', ok),
]);
await compareTables(['invoices', 'payment_proofs', 'payments', 'transactions']);
await finish();
