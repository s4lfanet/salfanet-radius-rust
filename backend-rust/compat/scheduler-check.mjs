// The built-in scheduler of the Rust backend, on its own copy of the database. `seed` runs before the server starts,
// `verify` after: a job made due every minute must run and write its history, a disabled one and the router jobs
// (router access is off) must not. Rust only; the legacy scheduler is a separate Node process.
import './guard.mjs';
import { readFileSync } from 'node:fs';
import { PrismaClient } from '@prisma/client';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const url = new URL(process.env.DATABASE_URL);
url.pathname = `/${fixtures.rustDatabase}`;
const prisma = new PrismaClient({ datasourceUrl: url.href });
const run = (sql) => prisma.$executeRawUnsafe(sql);
let failures = 0;
const check = (label, ok, got) => {
  if (ok) console.log(`ok   ${label}`);
  else { failures++; console.log(`DIFF ${label}: ${JSON.stringify(got, (k, v) => (typeof v === 'bigint' ? Number(v) : v))}`); }
};

if (process.argv[2] === 'seed') {
  await run('DELETE FROM cron_history');
  await run('DELETE FROM cron_lock');
  await run('DELETE FROM cron_schedule_config');
  const config = (job, schedule, enabled) => run(`INSERT INTO cron_schedule_config (jobType, schedule, enabled, updatedAt) VALUES ('${job}', '${schedule}', ${enabled}, NOW(3))`);
  await config('webhook_log_cleanup', '* * * * *', 1);
  await config('activity_log_cleanup', '* * * * *', 0);
  await config('external_task_processor', '* * * * *', 1);
  // Switched off so that a catch-up at start does not add rows.
  for (const job of ['invoice_generate', 'auto_renewal', 'auto_stop']) await config(job, '0 0 1 1 *', 0);
} else {
  const history = () => prisma.$queryRawUnsafe('SELECT jobType, status, result FROM cron_history');
  let rows = [];
  for (let i = 0; i < 100 && !rows.some((r) => r.jobType === 'webhook_log_cleanup' && r.status !== 'running'); i++) {
    await new Promise((done) => setTimeout(done, 1000));
    rows = await history();
  }
  // The other jobs of the same minute get a moment to show up.
  await new Promise((done) => setTimeout(done, 3000));
  rows = await history();
  const of = (job) => rows.filter((r) => r.jobType === job);
  check('due job ran and recorded success', of('webhook_log_cleanup').some((r) => r.status === 'success'), rows);
  check('disabled job did not run', of('activity_log_cleanup').length === 0, rows);
  check('router job did not run without router access', of('external_task_processor').length === 0, rows);
  const [held] = await prisma.$queryRawUnsafe("SELECT COUNT(*) AS n FROM cron_lock WHERE job_key = 'webhook_log_cleanup'");
  check('lock released', Number(held.n) === 0, held);
}
await prisma.$disconnect();
console.log(failures ? `${failures} difference(s)` : 'no differences');
process.exit(failures ? 1 : 0);
