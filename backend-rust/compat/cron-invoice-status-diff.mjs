// POST /api/cron, job invoice_status_update, on both backends, each on its own copy of the database. Compared: the
// responses, the invoices left behind and the history of the manual run.
import { readFileSync } from 'node:fs';
import { PrismaClient } from '@prisma/client';
import { check, compareTables, finish, scenario, seed, weak } from './write-diff.mjs';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const started = sql(Date.now() - 1000);
const old = sql(Date.now() - 200 * 86_400_000);
const HOUR = 3_600_000;

await seed(`DELETE FROM cron_lock`);
let n = 0;
const invoice = (status, hours) => { n++; return seed(`INSERT INTO invoices (id, invoiceNumber, amount, status, dueDate, createdAt, updatedAt, invoiceType, addonAmount)
  VALUES ('av_i${n}', 'AV-${n}', 150000, '${status}', '${sql(Date.now() + hours * HOUR)}', '${old}', '${old}', 'MONTHLY', 0)`); };
// One hour either side of now: a limit shifted by the company zone would take the wrong ones.
for (const [status, hours] of [['PENDING', -240], ['PENDING', -1], ['PENDING', 1], ['PENDING', 240], ['PAID', -240], ['OVERDUE', -240], ['CANCELLED', -240]]) await invoice(status, hours);

const secret = { 'x-cron-secret': process.env.CRON_SECRET };
const post = (note, expect, extra = {}) => ({ method: 'POST', path: '/api/cron', body: { type: 'invoice_status_update' }, note, expect, ...extra });

await scenario('tagihan jatuh tempo', [post('dari cron runner', { status: 200, success: true }, { headers: secret })]);
await scenario('tagihan: tidak ada lagi', [post('jalan kedua', { status: 200, 'result.updated': 0 }, { headers: secret })]);
await invoice('PENDING', -2);
await scenario('tagihan: manual oleh super admin', [post('tombol di panel', { status: 200, success: true, 'result.updated': 1 }, { actor: 'super' })]);

await compareTables(['invoices']);
const kept = async (database) => {
  const url = new URL(process.env.DATABASE_URL);
  url.pathname = `/${database}`;
  const client = new PrismaClient({ datasourceUrl: url.href });
  const history = await client.$queryRawUnsafe(`SELECT jobType, status, result, error, completedAt IS NOT NULL AS done, duration IS NOT NULL AS timed FROM cron_history WHERE startedAt >= '${started}'`);
  const invoices = await client.$queryRawUnsafe(`SELECT invoiceNumber, status FROM invoices WHERE id LIKE 'av\\_%' ORDER BY invoiceNumber`);
  const locks = await client.$queryRawUnsafe(`SELECT job_key FROM cron_lock`);
  await client.$disconnect();
  return JSON.parse(JSON.stringify({ history, invoices, locks }, (_, v) => (typeof v === 'bigint' ? Number(v) : v)));
};
const [legacy, rust] = [await kept(fixtures.database), await kept(fixtures.rustDatabase)];
check('cron_history, tagihan, cron_lock', legacy, rust);
const overdue = legacy.invoices.filter((i) => i.status === 'OVERDUE').map((i) => i.invoiceNumber).join(',');
if (overdue !== 'AV-1,AV-2,AV-6,AV-8') weak(`legacy marked ${overdue}`);
if (legacy.history.length !== 1) weak(`legacy wrote ${legacy.history.length} history rows for one manual run`);
await finish();
