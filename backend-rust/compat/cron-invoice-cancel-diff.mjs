// POST /api/cron, job invoice_auto_cancel, on both backends, each on its own copy of the database. Compared: the
// responses, the invoices left behind, the activity log and the history of the manual run.
import { readFileSync } from 'node:fs';
import { PrismaClient } from '@prisma/client';
import { check, compareTables, finish, scenario, seed, weak } from './write-diff.mjs';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const started = sql(Date.now() - 1000);
const old = sql(Date.now() - 200 * 86_400_000);

await seed(`DELETE FROM cron_lock`);
// Only the rows below are candidates, so both sides list them in the same order.
await seed(`UPDATE invoices SET status = 'CANCELLED' WHERE status IN ('PENDING', 'OVERDUE') AND invoiceType = 'RENEWAL'`);
// The legacy day boundary comes from NEXT_PUBLIC_TIMEZONE (Jakarta here), whatever the company record says.
await seed(`UPDATE companies SET timezone = 'Asia/Jayapura'`);
await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('aw_plan', 'Paket AW', 100000, '${old}', '${old}', 10, 10, 'grp_aw', 'MONTHS', 1)`);

const DUE = '2026-10-10 16:59:59.000'; // 23:59:59 on the 10th in Jakarta
let n = 0;
const bill = async (note, o = {}) => {
  const k = String(++n).padStart(2, '0');
  const expires = o.expires === null ? 'NULL' : `'${o.expires ?? '2026-11-10 16:59:59.000'}'`;
  await seed(`INSERT INTO pppoe_users (id, username, password, name, phone, status, profileId, subscriptionType, expiredAt, createdAt, updatedAt)
    VALUES ('aw_u${k}', 'u-aw${k}', 'x', 'Pelanggan ${note}', '0812', '${o.user ?? 'active'}', 'aw_plan', '${o.sub ?? 'PREPAID'}', ${expires}, '${old}', '${old}')`);
  await seed(`INSERT INTO invoices (id, invoiceNumber, userId, customerName, amount, status, dueDate, createdAt, updatedAt, invoiceType, addonAmount)
    VALUES ('aw_i${k}', 'AW-${k}', 'aw_u${k}', ${o.customer === undefined ? `'Nama ${note}'` : o.customer}, 150000, '${o.status ?? 'PENDING'}', '${DUE}', '${old}', '${old}', '${o.type ?? 'RENEWAL'}', 0)`);
};
await bill('01');                                                  // renewed: cancelled
await bill('02', { status: 'OVERDUE', customer: 'NULL' });         // cancelled, named by username
await bill('03', { expires: '2026-10-10 17:30:00.000' });          // already the 11th in Jakarta: cancelled
await bill('04', { expires: '2026-10-10 16:00:00.000', customer: `''` }); // same day: kept
await bill('05', { expires: '2026-10-09 18:00:00.000' });          // the 10th in Jakarta: kept
await bill('06', { expires: '2026-10-01 00:00:00.000' });          // not renewed: kept
await bill('07', { user: 'isolated' });
await bill('08', { sub: 'POSTPAID' });
await bill('09', { type: 'MONTHLY' });
await bill('10', { status: 'PAID' });
await bill('11', { expires: null });

const secret = { 'x-cron-secret': process.env.CRON_SECRET };
const post = (note, expect, extra = {}) => ({ method: 'POST', path: '/api/cron', body: { type: 'invoice_auto_cancel' }, note, expect, ...extra });

await scenario('tagihan basi', [post('dari cron runner', { status: 200, success: true, 'result.total': 6, 'result.cancelled': 3 }, { headers: secret })]);
await scenario('tagihan basi: tidak ada lagi', [post('jalan kedua', { status: 200, 'result.total': 3, 'result.cancelled': 0 }, { headers: secret })]);
await bill('12');
await scenario('tagihan basi: manual oleh super admin', [post('tombol di panel', { status: 200, success: true, 'result.cancelled': 1 }, { actor: 'super' })]);

await compareTables(['invoices']);
const kept = async (database) => {
  const url = new URL(process.env.DATABASE_URL);
  url.pathname = `/${database}`;
  const client = new PrismaClient({ datasourceUrl: url.href });
  const history = await client.$queryRawUnsafe(`SELECT jobType, status, result, error, completedAt IS NOT NULL AS done, duration IS NOT NULL AS timed FROM cron_history WHERE startedAt >= '${started}'`);
  const log = await client.$queryRawUnsafe(`SELECT userId, username, userRole, action, description, module, status, metadata FROM activity_logs WHERE action = 'auto_cancel_stale_invoice' AND createdAt >= '${started}' ORDER BY description`);
  const locks = await client.$queryRawUnsafe(`SELECT job_key FROM cron_lock`);
  await client.$disconnect();
  return JSON.parse(JSON.stringify({ history, log, locks }, (_, v) => (typeof v === 'bigint' ? Number(v) : v)));
};
const [legacy, rust] = [await kept(fixtures.database), await kept(fixtures.rustDatabase)];
check('cron_history, activity_logs, cron_lock', legacy, rust);
if (legacy.log.length !== 2) weak(`legacy wrote ${legacy.log.length} log rows, expected 2`);
if (legacy.history.length !== 1) weak(`legacy wrote ${legacy.history.length} history rows for one manual run`);
await finish();
