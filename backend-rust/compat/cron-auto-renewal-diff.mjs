// POST /api/cron, job auto_renewal, on both backends, each on its own copy of the database, with stand-ins for the
// routers, `radclient` and the WhatsApp gateway. This job takes money from a balance, so balances, invoices and the
// ledger are compared row by row. No real MikroTik, FreeRADIUS or gateway is used.
import { randomBytes } from 'node:crypto';
import { createServer } from 'node:http';
import { readFileSync } from 'node:fs';
import { PrismaClient } from '@prisma/client';
import { DONE, router, row } from './standin-router.mjs';
import { check, compareTables, finish, scenario, seed, tamper, weak } from './write-diff.mjs';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const made = new Map();
const credential = (who) => made.get(who) ?? made.set(who, randomBytes(9).toString('hex')).get(who);
const DAY = 86_400_000;
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const started = sql(Date.now() - 1000);
const old = sql(Date.now() - 200 * DAY);
// A bill made on the day its customer signed up counts as their first bill.
const raised = sql(Date.now() - 10 * DAY);

// ── Stand-ins ──
const heard = { legacy: [], rust: [] };
const SECRETS = [{ '.id': '*A', name: 'u-ar_ppp', disabled: 'true', profile: 'x' }, { '.id': '*C', name: 'u-ar_post', disabled: 'false' }];
const HOTSPOT = [{ '.id': '*H1', name: 'u-ar_hot' }];
const PPP = [{ '.id': '*1', name: 'u-ar_ppp' }, { '.id': '*2', name: 'u-ar_new' }, { '.id': '*3', name: 'u-ar_radius' }, { '.id': '*4', name: 'u-ar_post' }];
const ACTIVE = [{ '.id': '*9', user: 'u-ar_hot' }];
const answer = (command, rest) => {
  const filters = rest.filter((w) => w.startsWith('?')).map((w) => w.slice(1).split('='));
  const list = (rows) => [...rows.filter((r) => filters.every(([k, ...v]) => r[k] === v.join('='))).map(row), DONE];
  if (command === '/ppp/secret/print') return list(SECRETS);
  if (command === '/ip/hotspot/user/print') return list(HOTSPOT);
  if (command === '/ppp/active/print') return list(PPP);
  if (command === '/ip/hotspot/active/print') return list(ACTIVE);
  return [DONE];
};
const refuse = (command) => (command === '/login' ? [['!trap', '=message=invalid user name or password (6)'], DONE] : [DONE]);
const PORTS = { legacy: { local: 28771, radius: 28772, refused: 28773 }, rust: { local: 28781, radius: 28782, refused: 28783 } };
for (const [side, ports] of Object.entries(PORTS)) {
  await router(heard, side, 'local', ports.local, answer);
  await router(heard, side, 'radius', ports.radius, answer);
  await router(heard, side, 'refused', ports.refused, refuse);
}
const messages = { legacy: [], rust: [] };
const gateway = createServer((req, res) => {
  let body = '';
  req.on('data', (chunk) => { body += chunk; });
  req.on('end', () => {
    messages[req.headers['user-agent'] === 'salfanet-radius' ? 'rust' : 'legacy'].push(`${req.method} ${req.url} ${body}`);
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end(JSON.stringify({ status: true }));
  });
});
await new Promise((done) => gateway.listen(3205, '127.0.0.1', done));

// ── The data ──
await seed(`UPDATE pppoe_users SET autoRenewal = 0`);
await seed(`UPDATE nas SET isActive = 0`);
await seed(`DELETE FROM cron_lock`);
await seed(`DELETE FROM whatsapp_providers`);
await seed(`DELETE FROM whatsapp_history`);
await seed(`DELETE FROM whatsapp_templates WHERE type = 'auto-renewal-success'`);
await seed(`DELETE FROM transactions WHERE categoryId IN (SELECT id FROM transaction_categories WHERE name = 'Subscription')`);
await seed(`DELETE FROM transaction_categories WHERE name = 'Subscription'`); // the job makes it
await seed(`INSERT INTO whatsapp_providers (id, name, type, apiKey, apiUrl, isActive, priority, createdAt, updatedAt)
  VALUES ('ar_wa', 'Uji', 'fonnte', '${credential('gateway')}', 'http://127.0.0.1:3205/send', 1, 0, '${old}', '${old}')`);
const NAMES = ['customerName', 'customerId', 'username', 'profileName', 'area', 'address', 'amount', 'newBalance', 'expiredDate', 'companyName', 'companyPhone', 'lain'];
await seed(`INSERT INTO whatsapp_templates (id, name, type, message, isActive, createdAt, updatedAt)
  VALUES ('ar_tpl', 'Perpanjangan', 'auto-renewal-success', '${NAMES.map((k) => `${k}={{${k}}}`).join('\\n')}', 1, '${old}', '${old}')`);
// Another zone than NEXT_PUBLIC_TIMEZONE: the legacy job mixes the two when it counts a new expiry.
await seed(`UPDATE companies SET name = 'ISP Uji', phone = '0811-22', timezone = 'Asia/Jayapura'`);
const nas = (id, n, name, mode, active) => seed(`INSERT INTO nas (id, name, nasname, shortname, ipAddress, username, password, port, secret, authMode, isActive, createdAt, updatedAt)
  VALUES ('${id}', 'Router ${id}', '192.0.2.${n}', '${id}', '127.0.0.1', 'admin', '${credential('router')}', ${PORTS.legacy[name]}, '${credential(id)}', '${mode}', ${active}, '${old}', '${old}')`);
await nas('ar_local', 241, 'local', 'local', 1);
await nas('ar_rad', 242, 'radius', 'radius', 0);
await nas('ar_no', 243, 'refused', 'local', 0);
for (const name of ['local', 'radius', 'refused']) await tamper(`UPDATE nas SET port = ${PORTS.rust[name]} WHERE port = ${PORTS.legacy[name]}`);
await seed(`INSERT INTO pppoe_areas (id, name, isActive, createdAt, updatedAt) VALUES ('ar_area', 'Area AR', 1, '${old}', '${old}')`);
const plan = (id, price, unit, value, ppn = 0, rate = 11) => seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue, ppnActive, ppnRate)
  VALUES ('${id}', 'Paket ${id}', ${price}, '${old}', '${old}', 10, 10, 'grp_${id}', '${unit}', ${value}, ${ppn}, ${rate})`);
await plan('ar_month', 150000, 'MONTHS', 1);
await plan('ar_tax', 100050, 'MONTHS', 2, 1, 11);
await plan('ar_days', 50000, 'DAYS', 30);

const at = (days) => sql(Math.floor(Date.now() / 1000) * 1000 + days * DAY);
const customer = (id, o = {}) => seed(`INSERT INTO pppoe_users (id, username, password, name, phone, address, customer_id, status, profileId, areaId, routerId, subscriptionType, autoRenewal, balance, discount, expiredAt, createdAt, updatedAt)
  VALUES ('${id}', 'u-${id}', '${credential(id)}', '${o.name ?? `Pelanggan ${id}`}', '${o.phone ?? '081234567'}', ${o.address ? `'${o.address}'` : 'NULL'}, ${o.cid ? `'${o.cid}'` : 'NULL'}, '${o.status ?? 'active'}', ${o.plan === null ? 'NULL' : `'${o.plan ?? 'ar_month'}'`}, 'ar_area',
  ${o.router ? `'${o.router}'` : 'NULL'}, '${o.sub ?? 'PREPAID'}', ${o.auto ?? 1}, ${o.balance ?? 500000}, ${o.discount ?? 0}, '${o.expires ?? at(2)}', '${old}', '${old}')`);
const invoice = (id, user, status, amount, type = 'MONTHLY', created = raised) => seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, dueDate, createdAt, updatedAt, invoiceType, addonAmount)
  VALUES ('${id}', '${id}', '${user}', ${amount}, '${status}', '${at(1)}', '${created}', '${old}', '${type}', 0)`);
const radius = async (user, nasId) => {
  const id = nasId ? `'${nasId}'` : 'NULL';
  await seed(`INSERT INTO radcheck (username, attribute, op, value, nas_identifier) VALUES ('u-${user}', 'Cleartext-Password', ':=', 'lama', ${id})`);
  await seed(`INSERT INTO radusergroup (username, groupname, priority, nas_identifier) VALUES ('u-${user}', 'isolir', 1, ${id})`);
  await seed(`INSERT INTO radreply (username, attribute, op, value, nas_identifier) VALUES ('u-${user}', 'Reply-Message', ':=', 'Akun diisolir', ${id})`);
};

await customer('ar_exact', { balance: 150000, address: 'Jl. Melati 2', cid: 'AR001' });
await customer('ar_short', { balance: 149999 });
await customer('ar_tax', { plan: 'ar_tax', balance: 111056 });
await customer('ar_taxshort', { plan: 'ar_tax', balance: 111055 });
await customer('ar_disc', { discount: 999999, balance: 0 });
await customer('ar_days', { plan: 'ar_days', phone: '' });
await customer('ar_bills'); await invoice('ar_i1', 'ar_bills', 'PENDING', 150000); await invoice('ar_i2', 'ar_bills', 'OVERDUE', 175000, 'RENEWAL');
await invoice('ar_i3', 'ar_bills', 'CANCELLED', 1);
// Only their own payment paths may settle these two.
await invoice('ar_i4', 'ar_bills', 'PENDING', 50000, 'TOPUP'); await invoice('ar_i5', 'ar_bills', 'PENDING', 60000, 'ADDON');
await customer('ar_billshort', { balance: 200000 }); await invoice('ar_i6', 'ar_billshort', 'PENDING', 150000); await invoice('ar_i7', 'ar_billshort', 'OVERDUE', 175000);
await customer('ar_fee'); await invoice('ar_i8', 'ar_fee', 'PENDING', 200000, 'INSTALLATION');
await customer('ar_first'); await invoice('ar_i9', 'ar_first', 'PENDING', 100000, 'MONTHLY', old);
await customer('ar_late', { expires: at(-40), status: 'isolated', router: 'ar_local' }); await radius('ar_late', 'ar_local'); await radius('ar_late', 'ar_rad');
await customer('ar_radius', { expires: at(-1), status: 'isolated', router: 'ar_rad' }); await radius('ar_radius', 'ar_rad');
await customer('ar_nort', { expires: at(-1), status: 'isolated', name: '' }); await radius('ar_nort', null); await radius('ar_nort', 'ar_rad');
await customer('ar_dead', { expires: at(-1), status: 'isolated', router: 'ar_no' }); await radius('ar_dead', 'ar_no');
await customer('ar_noplan', { plan: null });
await customer('ar_far', { expires: at(4) });
await customer('ar_off', { auto: 0 });
await customer('ar_post', { sub: 'POSTPAID' });
await customer('ar_stop', { status: 'stop' });

// ── The runs ──
const secret = { 'x-cron-secret': process.env.CRON_SECRET };
const post = (note, expect, extra = {}) => ({ method: 'POST', path: '/api/cron', body: { type: 'auto_renewal' }, note, expect, ...extra });
const radclient = (side) => {
  try { return readFileSync(`${process.env.RADCLIENT_LOGS}/${side}`, 'utf8').split('--end--\n').filter(Boolean).sort(); } catch { return []; }
};
await scenario('perpanjangan otomatis', [post('dari cron runner', { status: 200, success: true, 'result.total': 15, 'result.renewed': 11, 'result.skipped': 4 }, { headers: secret })]);
await scenario('perpanjangan otomatis: tidak menagih dua kali', [post('jalan kedua', { status: 200, 'result.renewed': 0 }, { headers: secret })]);
await customer('ar_manual', { phone: '' });
await scenario('perpanjangan otomatis: manual oleh super admin', [post('tombol di panel', { status: 200, success: true, 'result.renewed': 1 }, { actor: 'super' })]);
await new Promise((done) => setTimeout(done, 3000)); // the legacy router calls and pushes are not awaited

const sorted = (side) => heard[side].map((c) => JSON.stringify(c)).sort();
check('perintah router', sorted('legacy'), sorted('rust'));
check('paket CoA', radclient('legacy'), radclient('rust'));
check('pesan WhatsApp', [...messages.legacy].sort(), [...messages.rust].sort());
if (!sorted('legacy').join('\n').includes('=name=u-ar_late')) weak('legacy did not touch the secret of the isolated customer');
if (messages.legacy.length < 7) weak(`legacy sent ${messages.legacy.length} WhatsApp messages`);
await compareTables(['radcheck', 'radusergroup', 'radreply']);
await compareTables(['whatsapp_history'], { unordered: ['whatsapp_history'] });

const kept = async (database) => {
  const url = new URL(process.env.DATABASE_URL);
  url.pathname = `/${database}`;
  const client = new PrismaClient({ datasourceUrl: url.href });
  const q = async (text) => JSON.parse(JSON.stringify(await client.$queryRawUnsafe(text), (_, v) => (typeof v === 'bigint' ? Number(v) : v)));
  // A new expiry counted from now differs by the moment the request ran: compared to the minute.
  const users = await q(`SELECT id, status, balance, DATE_FORMAT(expiredAt, '%Y-%m-%d %H:%i') AS expires FROM pppoe_users WHERE id LIKE 'ar\\_%' ORDER BY id`);
  const invoices = await q(`SELECT id, status, amount, paymentMethod, paidAt IS NOT NULL AS paid FROM invoices WHERE id LIKE 'ar\\_%' ORDER BY id`);
  const ledger = await q(`SELECT t.amount, t.type, t.description, t.reference, t.notes, t.createdBy, c.name AS category, c.type AS categoryType, c.description AS categoryText
    FROM transactions t JOIN transaction_categories c ON c.id = t.categoryId WHERE t.createdAt >= '${started}' ORDER BY t.reference`);
  const categories = await q(`SELECT COUNT(*) AS n FROM transaction_categories WHERE name = 'Subscription'`);
  const notices = (await q(`SELECT userId, title, body, url FROM customer_app_notices WHERE createdAt >= '${started}'`)).map((r) => JSON.stringify(r)).sort();
  const admin = (await q(`SELECT type, title, message, link FROM notifications WHERE type = 'payment_received' AND createdAt >= '${started}'`)).map((r) => JSON.stringify(r)).sort();
  const history = await q(`SELECT jobType, status, result, error FROM cron_history WHERE startedAt >= '${started}'`);
  const locks = await q(`SELECT job_key FROM cron_lock`);
  await client.$disconnect();
  return { users, invoices, ledger, categories, notices, admin, history, locks };
};
const [legacy, rust] = [await kept(fixtures.database), await kept(fixtures.rustDatabase)];
for (const key of Object.keys(legacy)) check(key, legacy[key], rust[key]);
if (legacy.ledger.length !== 12) weak(`legacy wrote ${legacy.ledger.length} ledger rows, expected 12`);
const taken = legacy.users.find((u) => u.id === 'ar_bills');
if (taken?.balance !== 175000) weak(`legacy left ${taken?.balance} for two open bills, expected 175000`);
if (!legacy.notices.length) weak('legacy stored no customer notice');
await finish();
