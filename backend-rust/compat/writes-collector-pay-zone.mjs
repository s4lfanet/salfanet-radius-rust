// POST /api/collector/mark-paid for a company in another zone than the server: the legacy code reads the calendar day
// in NEXT_PUBLIC_TIMEZONE (Jakarta here) and ends that day in the company's zone. `set-zone.mjs Asia/Jayapura` must
// have run before the databases were cloned and the servers started.
import { readFileSync } from 'node:fs';
import { SignJWT } from 'jose';
import { compareTables, compareTimes, finish, scenario, seed } from './write-diff.mjs';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const token = await new SignJWT({ id: 'wz_a', role: 'collector', type: 'admin_user' }).setProtectedHeader({ alg: 'HS256' })
  .setIssuedAt().setExpirationTime('1h').sign(new TextEncoder().encode(fixtures.secrets.portal));

const DAY = 86_400_000;
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const old = sql(Date.now() - 200 * DAY);
// 16:00 UTC on a 10th about a month ahead: still the 10th in Jakarta, already the 11th in Jayapura.
const later = new Date(Date.now() + 40 * DAY);
const tenth = Date.UTC(later.getUTCFullYear(), later.getUTCMonth(), 10, 16);

await seed(`INSERT INTO pppoe_areas (id, name, isActive, createdAt, updatedAt) VALUES ('wz_area', 'Area WZ', 1, '${old}', '${old}')`);
await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('wz_m1', 'Paket WZ', 100000, '${old}', '${old}', 10, 10, 'grp_wz', 'MONTHS', 1)`);
await seed(`INSERT INTO admin_users (id, username, password, name, role, isActive, area_id, createdAt, updatedAt)
  VALUES ('wz_a', 'wz_a', 'x', 'Kolektor WZ', 'COLLECTOR', 1, 'wz_area', '${old}', '${old}')`);
const customer = async (id, type, billingDay, expires, due) => {
  await seed(`INSERT INTO pppoe_users (id, username, password, name, phone, status, profileId, areaId, subscriptionType, postpaidIsolirMode, billingDay, expiredAt, createdAt, updatedAt)
    VALUES ('${id}', 'u-${id}', 'pw-${id}', 'Pelanggan ${id}', '', 'active', 'wz_m1', 'wz_area', '${type}', 'DUE_DATE', ${billingDay}, '${sql(expires)}', '${old}', '${old}')`);
  // An earlier paid bill, so that the one collected below is a renewal.
  for (const [prefix, status, dueDate, created] of [['h', 'PAID', old, old], ['i', 'PENDING', sql(due), sql(Date.now() - 30 * DAY)]]) {
    await seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, dueDate, createdAt, updatedAt, customerName, customerUsername, invoiceType, addonAmount)
      VALUES ('${prefix}_${id}', 'WZ-${prefix}-${id}', '${id}', 150000, '${status}', '${dueDate}', '${created}', '${old}', 'Pelanggan ${id}', 'u-${id}', 'MONTHLY', 0)`);
  }
};
await customer('wz1', 'PREPAID', 'NULL', tenth, Date.now() + 3 * DAY);
await customer('wz2', 'POSTPAID', 11, Date.now() + 2 * DAY, tenth);

const pay = (invoiceId, note) => ({ method: 'POST', path: '/api/collector/mark-paid', cookie: `collector-token=${token}`, body: { invoiceId }, note, expect: { status: 200, success: true } });
await scenario('mark-paid: zona perusahaan berbeda dari server', [
  pay('i_wz1', 'prabayar, masih berjalan'),
  pay('i_wz2', 'pascabayar, tanggal tagih 11'),
]);
await compareTables(['invoices', 'payments', 'transactions', 'pppoe_users']);
await compareTimes('pppoe_users', 'id', ['expiredAt'], { where: "id LIKE 'wz%'" });
await finish();
