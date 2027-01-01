// POST /api/cron, job invoice_generate, on both backends, each on its own copy of the database. Compared: the
// responses, the bills and their addon lines (without the random id, number and token), the admin and customer
// notices and the history of the manual run.
import { readFileSync } from 'node:fs';
import { PrismaClient } from '@prisma/client';
import { check, finish, scenario, seed, weak } from './write-diff.mjs';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const DAY = 86_400_000;
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const started = sql(Date.now() - 1000);
const old = sql(Date.now() - 200 * DAY);
const BASE = 'https://isp.example.invalid';

await seed(`DELETE FROM cron_lock`);
// The calendar day is read in NEXT_PUBLIC_TIMEZONE (Jakarta here), the end of the day in the company's zone.
await seed(`UPDATE companies SET timezone = 'Asia/Jayapura', invoiceGenerateDays = 7, baseUrl = '${BASE}'`);
const plan = (id, price, ppn, rate) => seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue, ppnActive, ppnRate)
  VALUES ('${id}', 'Paket ${id}', ${price}, '${old}', '${old}', 10, 10, '${id}', 'MONTHS', 1, ${ppn}, ${rate})`);
await plan('ag_plain', 150000, 0, 11);
await plan('ag_ppn', 100005, 1, 11);

// Noon in Jakarta, `days` from today.
const today = new Date(Date.now() + 7 * 3_600_000);
const noon = (days) => sql(Date.UTC(today.getUTCFullYear(), today.getUTCMonth(), today.getUTCDate() + days, 5));
const customer = (id, o = {}) => seed(`INSERT INTO pppoe_users (id, username, password, name, phone, email, address, status, profileId, subscriptionType, billingDay, discount, expiredAt, createdAt, updatedAt)
  VALUES ('${id}', 'u-${id}', 'x', 'Pelanggan ${id}', '081234', ${o.email === undefined ? 'NULL' : `'${o.email}'`}, ${o.address ? `'${o.address}'` : 'NULL'}, '${o.status ?? 'active'}',
  ${o.plan === null ? 'NULL' : `'${o.plan ?? 'ag_plain'}'`}, '${o.sub ?? 'PREPAID'}', ${o.billing === undefined ? 1 : o.billing}, ${o.discount ?? 0},
  ${o.expires === undefined ? `'${noon(3)}'` : o.expires === null ? 'NULL' : `'${o.expires}'`}, '${o.created ?? old}', '${old}')`);
const bill = (id, user, status, due, created = old, type = 'MONTHLY') => seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, dueDate, createdAt, updatedAt, invoiceType, addonAmount)
  VALUES ('${id}', '${id}', '${user}', 1, '${status}', '${due}', '${created}', '${old}', '${type}', 0)`);

await customer('ag_soon', { address: 'Jl. Mawar 1', email: 'a@example.invalid' });
await customer('ag_h7', { expires: noon(7), email: '' });
await customer('ag_h8', { expires: noon(8) });
await customer('ag_late', { expires: noon(-5), status: 'isolated' });
await customer('ag_noexp', { expires: null });
await customer('ag_stop', { status: 'stop' });
await customer('ag_noplan', { plan: null });
await customer('ag_ppn', { plan: 'ag_ppn' });
await customer('ag_disc', { discount: 999999 });
await customer('ag_addon', { plan: 'ag_ppn', discount: 5 });
await customer('ag_billed'); await bill('ag_i1', 'ag_billed', 'PENDING', noon(3), old, 'RENEWAL');
await customer('ag_void'); await bill('ag_i2', 'ag_void', 'CANCELLED', noon(3), old, 'RENEWAL');
for (const [id, billing] of [['ag_b1', 1], ['ag_b15', 15], ['ag_b31', 31], ['ag_bnull', 'NULL']]) await customer(id, { sub: 'POSTPAID', billing });
// Signed up today: the cycle that was due on the 1st is not theirs if a first bill was raised then.
await customer('ag_newbill', { sub: 'POSTPAID', created: noon(0) }); await bill('ag_i3', 'ag_newbill', 'PAID', noon(40), noon(0), 'INSTALLATION');
await customer('ag_newfree', { sub: 'POSTPAID', created: noon(0) });

const addon = (id, price, recurring, active) => seed(`INSERT INTO addon_types (id, name, price, isRecurring, isActive, createdAt, updatedAt) VALUES ('${id}', 'Addon ${id}', ${price}, ${recurring}, ${active}, '${old}', '${old}')`);
await addon('ag_t1', 25000, 1, 1); await addon('ag_t2', 10000, 1, 1); await addon('ag_t3', 5000, 0, 1); await addon('ag_t4', 7000, 1, 0);
const has = (n, type, override, ended) => seed(`INSERT INTO customer_addons (id, pppoe_user_id, addon_type_id, priceOverride, startDate, endDate, createdAt)
  VALUES ('ag_c${n}', 'ag_addon', '${type}', ${override}, '${old}', ${ended ? `'${old}'` : 'NULL'}, '${old}')`);
await has(1, 'ag_t1', 'NULL'); await has(2, 'ag_t2', 8000); await has(3, 'ag_t3', 'NULL'); await has(4, 'ag_t4', 'NULL'); await has(5, 'ag_t1', 1, true);

const secret = { 'x-cron-secret': process.env.CRON_SECRET };
const post = (note, expect, extra = {}) => ({ method: 'POST', path: '/api/cron', body: { type: 'invoice_generate' }, note, expect, ...extra });
await scenario('buat tagihan', [post('dari cron runner', { status: 200, success: true }, { headers: secret })]);
await scenario('buat tagihan: manual oleh super admin', [post('tombol di panel, pascabayar ikut', { status: 200, success: true }, { actor: 'super' })]);
await scenario('buat tagihan: tidak ada lagi', [post('jalan ketiga', { status: 200, 'result.generated': 0 }, { headers: secret })]);
await new Promise((done) => setTimeout(done, 3000)); // the legacy pushes are not awaited

const kept = async (database) => {
  const url = new URL(process.env.DATABASE_URL);
  url.pathname = `/${database}`;
  const client = new PrismaClient({ datasourceUrl: url.href });
  const q = async (text) => JSON.parse(JSON.stringify(await client.$queryRawUnsafe(text), (_, v) => (typeof v === 'bigint' ? Number(v) : v)));
  const made = `createdAt >= '${started}' AND id NOT LIKE 'ag\\\\_i%' AND id NOT LIKE 'ub\\\\_%'`; // ub_: fixture bills dated later than now
  const bills = await q(`SELECT userId, amount, baseAmount, addonAmount, CAST(taxRate AS CHAR) AS taxRate, dueDate, status, invoiceType, customerName, customerPhone, customerEmail, customerUsername, sentReminders FROM invoices WHERE ${made} ORDER BY userId, dueDate`);
  const lines = await q(`SELECT i.userId, a.addon_type_id, a.addonName, a.amount FROM invoice_addons a JOIN invoices i ON i.id = a.invoice_id WHERE i.createdAt >= '${started}' ORDER BY i.userId, a.addon_type_id, a.amount`);
  const random = await q(`SELECT id, invoiceNumber, paymentToken, paymentLink FROM invoices WHERE ${made}`);
  const odd = random.filter((r) => !(/^[A-Za-z0-9_-]{21}$/.test(r.id) && /^INV-\d{8}-[0-9A-F]{6}$/.test(r.invoiceNumber) && /^[0-9a-f]{64}$/.test(r.paymentToken) && r.paymentLink === `${BASE}/pay/${r.paymentToken}`));
  const shaped = odd.length === 0;
  if (odd.length) console.log(`     ${database}: ${odd.length} dari ${random.length} berbentuk lain, mis. id=${odd[0].id} nomor=${odd[0].invoiceNumber} link=${String(odd[0].paymentLink).slice(0, 60)}`);
  const plain = (rows) => rows.map((r) => JSON.stringify(r).replace(/INV-\d{8}-[0-9A-F]{6}/g, 'INV')).sort();
  const admin = plain(await q(`SELECT type, title, message, link, isRead FROM notifications WHERE type = 'invoice_generated' AND createdAt >= '${started}'`));
  const notices = plain(await q(`SELECT userId, title, body, url FROM customer_app_notices WHERE createdAt >= '${started}'`));
  const history = await q(`SELECT jobType, status, result, error, completedAt IS NOT NULL AS done, duration IS NOT NULL AS timed FROM cron_history WHERE startedAt >= '${started}'`);
  const locks = await q(`SELECT job_key FROM cron_lock`);
  await client.$disconnect();
  return { bills, lines, shaped, admin, notices, history, locks };
};
const [legacy, rust] = [await kept(fixtures.database), await kept(fixtures.rustDatabase)];
for (const key of ['bills', 'lines', 'shaped', 'admin', 'notices', 'history', 'locks']) check(key, legacy[key], rust[key]);

const mine = [...new Set(legacy.bills.map((b) => b.userId).filter((u) => u.startsWith('ag_')))].sort().join(' ');
// On the 1st, the day a postpaid cycle is due, ag_newbill is billed too.
const newbill = today.getUTCDate() === 1 ? 'ag_newbill ' : '';
const wanted = `ag_addon ag_b1 ag_b15 ag_b31 ag_bnull ag_disc ag_h7 ag_late ${newbill}ag_newfree ag_ppn ag_soon ag_void`;
if (mine !== wanted) weak(`legacy billed ${mine}`);
if (!legacy.shaped) weak('legacy ids, numbers or links are not shaped as expected');
if (!legacy.bills.length || !legacy.notices.length) weak('legacy left no bills or no customer notices');
if (legacy.history.length !== 1) weak(`legacy wrote ${legacy.history.length} history rows for one manual run`);
console.log(`     ${legacy.bills.length} tagihan, ${legacy.lines.length} baris addon, ${legacy.notices.length} pemberitahuan`);
await finish();
