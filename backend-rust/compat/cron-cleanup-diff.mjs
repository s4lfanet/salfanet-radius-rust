// POST /api/cron, the five cleanup jobs, on both backends, each on its own copy of the database. Compared: the
// responses and which rows are left. Every table gets rows on both sides of its age limit.
import { readFileSync } from 'node:fs';
import { PrismaClient } from '@prisma/client';
import { check, finish, scenario, seed, weak } from './write-diff.mjs';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const DAY = 86_400_000;
const ago = (days) => new Date(Date.now() - days * DAY).toISOString().replace('T', ' ').slice(0, 23);
const old = ago(200);

await seed(`DELETE FROM cron_lock`);
for (const table of ['activity_logs', 'collector_notifications', 'customer_app_notices', 'webhook_logs', 'cron_history', 'radpostauth', 'location_pings']) {
  await seed(`DELETE FROM ${table}`);
}
await seed(`INSERT INTO admin_users (id, username, password, name, role, isActive, createdAt, updatedAt)
  VALUES ('cl_col', 'cl_col', 'x', 'Kolektor CL', 'COLLECTOR', 1, '${old}', '${old}')`);
await seed(`INSERT INTO pppoe_users (id, username, password, name, phone, status, createdAt, updatedAt)
  VALUES ('cl_user', 'u-cl', 'x', 'Pelanggan CL', '', 'active', '${old}', '${old}')`);

// Ages in days, half a day either side of each limit.
for (const age of [1, 6.5, 7.5, 29.5, 30.5, 59.5, 60.5, 89.5, 90.5]) {
  const id = `cl_${String(age).replace('.', '_')}`;
  await seed(`INSERT INTO activity_logs (id, username, action, description, module, status, createdAt) VALUES ('${id}', 'x', 'a', 'd', 'system', 'success', '${ago(age)}')`);
  for (const [suffix, read] of [['r', `'${ago(age)}'`], ['u', 'NULL']]) {
    await seed(`INSERT INTO collector_notifications (id, collectorId, type, title, message, readAt, createdAt) VALUES ('${id}${suffix}', 'cl_col', 't', 't', 'm', ${read}, '${ago(age)}')`);
  }
  await seed(`INSERT INTO customer_app_notices (id, userId, title, body, createdAt) VALUES ('${id}', 'cl_user', 't', 'b', '${ago(age)}')`);
  await seed(`INSERT INTO webhook_logs (id, gateway, orderId, status, success, createdAt) VALUES ('${id}', 'g', 'o', 's', 1, '${ago(age)}')`);
  await seed(`INSERT INTO cron_history (id, jobType, status, startedAt) VALUES ('${id}', 'olt_poll', 'success', '${ago(age)}')`);
  // FreeRADIUS writes its own local time, which is the database's.
  await seed(`INSERT INTO radpostauth (username, pass, reply, authdate) VALUES ('${id}', '', 'Access-Accept', NOW() - INTERVAL ${age * 24} HOUR)`);
  await seed(`INSERT INTO location_pings (id, employee_id, attendance_id, latitude, longitude, recorded_at, received_at) VALUES ('${id}', 'cl_emp', 'cl_att', 0, 0, '${ago(age)}', '${ago(age)}')`);
}

const secret = { 'x-cron-secret': process.env.CRON_SECRET };
const JOBS = ['activity_log_cleanup', 'webhook_log_cleanup', 'cron_history_cleanup', 'radpostauth_cleanup', 'tracking_cleanup'];
const post = (type, note, expect, extra) => ({ method: 'POST', path: '/api/cron', body: { type }, note, expect, ...extra });
const ok = { status: 200, success: true };
await scenario('pembersihan: dari cron runner', [
  post('activity_log_cleanup', 'log aktivitas', { ...ok, 'result.deleted': 5, 'result.customerAppNotices': 7 }, { headers: secret }),
  post('webhook_log_cleanup', 'log webhook', { ...ok, 'result.deleted': 7 }, { headers: secret }),
  post('cron_history_cleanup', 'riwayat cron', { ...ok, 'result.deleted': 5 }, { headers: secret }),
  post('radpostauth_cleanup', 'log autentikasi', { ...ok, 'result.deleted': 5 }, { headers: secret }),
  post('tracking_cleanup', 'titik lokasi', { ...ok, 'result.deleted': 1 }, { headers: secret }),
]);
await scenario('pembersihan: manual oleh super admin', JOBS.map((type) => post(type, `${type} lagi`, ok, { actor: 'super' })));

const kept = async (database) => {
  const url = new URL(process.env.DATABASE_URL);
  url.pathname = `/${database}`;
  const client = new PrismaClient({ datasourceUrl: url.href });
  const q = async (text) => JSON.parse(JSON.stringify(await client.$queryRawUnsafe(text), (_, v) => (typeof v === 'bigint' ? Number(v) : v)));
  const left = {};
  for (const table of ['activity_logs', 'collector_notifications', 'customer_app_notices', 'webhook_logs', 'location_pings']) {
    left[table] = (await q(`SELECT id FROM ${table} ORDER BY id`)).map((r) => r.id);
  }
  left.radpostauth = (await q(`SELECT username FROM radpostauth ORDER BY username`)).map((r) => r.username);
  left.cron_history = (await q(`SELECT id FROM cron_history WHERE id LIKE 'cl\\_%' ORDER BY id`)).map((r) => r.id);
  left.runs = await q(`SELECT jobType, status, result, error FROM cron_history WHERE id NOT LIKE 'cl\\_%' ORDER BY jobType`);
  left.locks = await q(`SELECT job_key FROM cron_lock`);
  await client.$disconnect();
  return left;
};
const [legacy, rust] = [await kept(fixtures.database), await kept(fixtures.rustDatabase)];
for (const key of Object.keys(legacy)) check(key, legacy[key], rust[key]);
if (legacy.runs.length !== JOBS.length) weak(`legacy wrote ${legacy.runs.length} history rows for ${JOBS.length} manual runs`);
await finish();
