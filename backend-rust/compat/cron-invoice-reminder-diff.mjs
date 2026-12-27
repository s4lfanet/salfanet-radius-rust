// POST /api/cron, job invoice_reminder, on both backends, each on its own copy of the database, with a stand-in
// WhatsApp gateway. Compared: the responses, the messages to the gateway and the rows left behind. No e-mail is
// configured: the Rust backend does not send e-mail yet. No real gateway or phone is used.
import { randomBytes } from 'node:crypto';
import { createServer } from 'node:http';
import { readFileSync } from 'node:fs';
import { PrismaClient } from '@prisma/client';
import { check, compareTables, finish, scenario, seed, weak } from './write-diff.mjs';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const DAY = 86_400_000;
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const started = sql(Date.now() - 1000);
const old = sql(Date.now() - 200 * DAY);
// Bills made on the day their customer signed up count as first bills, so ordinary ones are made much later.
const raised = sql(Date.now() - 10 * DAY);

const messages = { legacy: [], rust: [] };
const gateway = createServer((req, res) => {
  let body = '';
  req.on('data', (chunk) => { body += chunk; });
  req.on('end', () => {
    messages[req.headers['user-agent'] === 'salfanet-radius' ? 'rust' : 'legacy'].push(`${req.method} ${req.url} ${body}`);
    // The number ending in 999 is one the gateway refuses.
    const refused = body.includes('999999999');
    res.writeHead(refused ? 500 : 200, { 'content-type': 'application/json' });
    res.end(JSON.stringify(refused ? { status: false, reason: 'ditolak' } : { status: true }));
  });
});
await new Promise((done) => gateway.listen(3204, '127.0.0.1', done));

await seed(`DELETE FROM cron_lock`);
await seed(`UPDATE invoices SET status = 'CANCELLED' WHERE status IN ('PENDING', 'OVERDUE')`);
await seed(`DELETE FROM email_settings`);
await seed(`DELETE FROM whatsapp_history`);
await seed(`DELETE FROM whatsapp_providers`);
await seed(`INSERT INTO whatsapp_providers (id, name, type, apiKey, apiUrl, isActive, priority, createdAt, updatedAt)
  VALUES ('rm_wa', 'Uji', 'fonnte', '${randomBytes(9).toString('hex')}', 'http://127.0.0.1:3204/send', 1, 0, '${old}', '${old}')`);
await seed(`DELETE FROM whatsapp_templates WHERE type IN ('invoice-reminder', 'invoice-overdue')`);
const NAMES = ['customerName', 'customerId', 'username', 'profileName', 'area', 'address', 'invoiceNumber', 'amount', 'dueDate', 'daysRemaining', 'daysOverdue', 'paymentLink', 'bankAccounts', 'companyName', 'companyPhone', 'lain'];
const template = (type) => seed(`INSERT INTO whatsapp_templates (id, name, type, message, isActive, createdAt, updatedAt)
  VALUES ('rm_${type}', '${type}', '${type}', '${type}\\n${NAMES.map((k) => `${k}={{${k}}}`).join('\\n')}', 1, '${old}', '${old}')`);
await template('invoice-reminder');
await template('invoice-overdue');
await seed(`UPDATE companies SET name = 'ISP Uji', phone = '0811-22', timezone = 'Asia/Jayapura'`);
await seed(`DELETE FROM whatsapp_reminder_settings`);
await seed(`INSERT INTO whatsapp_reminder_settings (id, enabled, reminderDays, reminderTime, batchSize, batchDelay, randomize, createdAt, updatedAt)
  VALUES ('rm', 1, '[-3,0,2]', '00:00', 2, 1, 0, '${old}', '${old}')`);
await seed(`INSERT INTO pppoe_areas (id, name, isActive, createdAt, updatedAt) VALUES ('rm_area', 'Area RM', 1, '${old}', '${old}')`);
await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('rm_plan', 'Paket RM', 100000, '${old}', '${old}', 10, 10, 'grp_rm', 'MONTHS', 1)`);

// Noon in Jayapura, `days` from the day it is there now.
const there = new Date(Date.now() + 9 * 3_600_000);
const noon = (days) => sql(Date.UTC(there.getUTCFullYear(), there.getUTCMonth(), there.getUTCDate() + days, 3));
const customer = (id, o = {}) => seed(`INSERT INTO pppoe_users (id, username, password, name, phone, address, customer_id, status, profileId, areaId, createdAt, updatedAt)
  VALUES ('${id}', 'u-${id}', 'x', 'Pelanggan ${id}', '081234567', ${o.address ? `'${o.address}'` : 'NULL'}, ${o.cid ? `'${o.cid}'` : 'NULL'}, 'active', 'rm_plan', 'rm_area', '${o.created ?? old}', '${old}')`);
const bill = async (id, days, o = {}) => {
  if (o.user !== null) await customer(id, o);
  await seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, dueDate, createdAt, updatedAt, invoiceType, addonAmount, customerName, customerPhone, customerUsername, paymentLink, sentReminders)
    VALUES ('${id}', '${id}', ${o.user === null ? 'NULL' : `'${id}'`}, 1250000, '${days < 0 ? 'OVERDUE' : 'PENDING'}', '${noon(days)}', '${raised}', '${old}', '${o.type ?? 'MONTHLY'}', 0,
    ${o.name === null ? 'NULL' : `'Nama ${id}'`}, ${o.phone === null ? 'NULL' : `'${o.phone ?? '081234567'}'`}, 'u-${id}', ${o.link ? `'${o.link}'` : 'NULL'}, ${o.claims ? `'${o.claims}'` : 'NULL'})`);
};
await bill('rm_h3', 3, { address: 'Jl. Mawar 1', cid: 'RM001', link: 'https://isp.example.invalid/pay/abc' });
await bill('rm_h0', 0, { name: null });
await bill('rm_late', -2);
await bill('rm_nophone', 3, { phone: null });
await bill('rm_refused', 3, { phone: '081999999999' });
await bill('rm_nouser', 0, { user: null });
await bill('rm_claimed', 3, { claims: '["w:3","p:3"]' });
await bill('rm_oldclaim', 3, { claims: '[3]' });
await bill('rm_otherday', 0, { claims: '["w:3"]' });
await bill('rm_notday', 2);
await bill('rm_install', 3, { type: 'INSTALLATION' });
await bill('rm_newbie', 3, { created: raised });

const secret = { 'x-cron-secret': process.env.CRON_SECRET };
const post = (note, expect, extra = {}) => ({ method: 'POST', path: '/api/cron', body: { type: 'invoice_reminder' }, note, expect, ...extra });
// The note words a failed send differently: the Rust backend no longer retries it, as the legacy does since #315.
await scenario('pengingat tagihan', [post('dari cron runner', { status: 200, success: true, 'result.total': 9 }, { headers: secret, ignore: ['note', 'message'] })]);
const held = new PrismaClient({ datasourceUrl: new URL(`/${fixtures.rustDatabase}`, process.env.DATABASE_URL).href });
const [refused] = await held.$queryRawUnsafe(`SELECT sentReminders FROM invoices WHERE id = 'rm_refused'`);
if (!refused.sentReminders?.includes('w:3')) weak('a refused reminder lost its claim on Rust');
await held.$disconnect();
// The pinned legacy code releases that claim; give it back on both so that the later runs compare.
await seed(`UPDATE invoices SET sentReminders = '["w:3","p:3"]' WHERE id = 'rm_refused'`);
await scenario('pengingat tagihan: diulang', [post('yang sudah terkirim tidak diulang', { status: 200, 'result.sent': 0 }, { headers: secret })]);
await seed(`UPDATE whatsapp_templates SET isActive = 0 WHERE type IN ('invoice-reminder', 'invoice-overdue')`);
await bill('rm_notpl', 3);
await scenario('pengingat tagihan: template mati', [post('klaim dilepas', { status: 200, 'result.reasons.noTemplate': 1 }, { headers: secret })]);
await seed(`UPDATE whatsapp_reminder_settings SET reminderDays = '[-25]'`);
await scenario('pengingat tagihan: tidak ada yang jatuh tempo', [post('catatan menjelaskan', { status: 200, 'result.total': 0 }, { headers: secret })]);
await seed(`UPDATE whatsapp_reminder_settings SET reminderDays = '[]'`);
await scenario('pengingat tagihan: tanpa hari', [post('tidak ada hari', { status: 200, 'result.total': 0 }, { headers: secret })]);
await seed(`UPDATE whatsapp_reminder_settings SET reminderDays = '[-3]', reminderTime = '99:99'`);
await scenario('pengingat tagihan: belum jam', [
  post('cron runner menunggu jam', { status: 200, 'result.note': 'Belum jam kirim (99:99)' }, { headers: secret }),
  post('tombol di panel tidak menunggu', { status: 200, success: true }, { actor: 'super' }),
]);
await seed(`UPDATE whatsapp_reminder_settings SET enabled = 0`);
await scenario('pengingat tagihan: dimatikan', [post('dinonaktifkan', { status: 200, 'result.total': 0 }, { headers: secret })]);
await new Promise((done) => setTimeout(done, 3000)); // the legacy pushes are not awaited

check('pesan WhatsApp', [...messages.legacy].sort(), [...messages.rust].sort());
if (messages.legacy.length < 5) weak(`legacy sent ${messages.legacy.length} WhatsApp messages`);
await compareTables(['whatsapp_history'], { unordered: ['whatsapp_history'] });
const kept = async (database) => {
  const url = new URL(process.env.DATABASE_URL);
  url.pathname = `/${database}`;
  const client = new PrismaClient({ datasourceUrl: url.href });
  const q = async (text) => JSON.parse(JSON.stringify(await client.$queryRawUnsafe(text), (_, v) => (typeof v === 'bigint' ? Number(v) : v)));
  const claims = await q(`SELECT id, sentReminders FROM invoices WHERE id LIKE 'rm\\_%' ORDER BY id`);
  const notices = (await q(`SELECT userId, title, body, url FROM customer_app_notices WHERE createdAt >= '${started}'`)).map((r) => JSON.stringify(r)).sort();
  const history = await q(`SELECT jobType, status, result, error FROM cron_history WHERE startedAt >= '${started}'`);
  const locks = await q(`SELECT job_key FROM cron_lock`);
  await client.$disconnect();
  return { claims, notices, history, locks };
};
const [legacy, rust] = [await kept(fixtures.database), await kept(fixtures.rustDatabase)];
for (const key of ['claims', 'notices', 'history', 'locks']) check(key, legacy[key], rust[key]);
if (!legacy.notices.length) weak('legacy stored no customer notice');
await finish();
