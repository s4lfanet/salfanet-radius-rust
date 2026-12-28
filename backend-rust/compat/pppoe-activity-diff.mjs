// GET /api/pppoe/users/{id}/activity on both backends, each on its own copy of the database.
import { finish, scenario, seed } from './write-diff.mjs';

const old = (day) => `2025-02-0${day} 03:00:00.000`;
await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('actv_plan', 'Paket Aktivitas ACTV', 100000, '${old(1)}', '${old(1)}', 20, 10, 'grp_actv', 'MONTHS', 1)`);
await seed(`INSERT INTO pppoe_users (id, username, password, name, phone, status, profileId, subscriptionType, postpaidIsolirMode, connectionType, createdAt, updatedAt)
  VALUES ('actv_u', 'actv-user', 'x', 'Aktivitas', '6283900001', 'active', 'actv_plan', 'PREPAID', 'DUE_DATE', 'PPPOE', '${old(1)}', '${old(1)}')`);
for (const [n, stop, seconds, down, up] of [[1, old(2), 3725, 1152, 5368709120], [2, null, null, 1023, 0], [3, old(4), 0, 1048576, 2621440]]) {
  await seed(`INSERT INTO radacct (acctsessionid, acctuniqueid, username, nasipaddress, acctstarttime, acctstoptime, acctsessiontime, acctinputoctets, acctoutputoctets, calledstationid, callingstationid, acctterminatecause, framedipaddress)
    VALUES ('actv-${n}', 'actv-uniq-${n}', 'actv-user', '192.0.2.1', '${old(n)}', ${stop ? `'${stop}'` : 'NULL'}, ${seconds ?? 'NULL'}, ${down}, ${up}, '', '${n === 2 ? '' : 'AA:0' + n}', '', '10.0.0.${n}')`);
  await seed(`INSERT INTO radpostauth (username, pass, reply, authdate) VALUES ('actv-user', '', '${n === 2 ? 'Access-Reject' : 'Access-Accept'}', '${old(n)}')`);
  await seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, dueDate, paidAt, createdAt, updatedAt)
    VALUES ('actv_i${n}', 'ACTV-${n}', 'actv_u', ${n}00000, '${n === 1 ? 'PAID' : 'PENDING'}', '${old(n)}', ${n === 1 ? `'${old(2)}'` : 'NULL'}, '${old(n)}', '${old(n)}')`);
}

const get = (query, note, expect, id = 'actv_u') => ({ method: 'GET', path: `/api/pppoe/users/${id}/activity?${query}`, actor: 'super', note, expect });
await scenario('customer activity', [
  get('', 'sessions by default', { status: 200, 'data.length': 3 }),
  get('type=sessions&limit=2', 'two sessions', { status: 200, 'data.length': 2 }),
  get('type=auth', 'sign-ins', { status: 200, 'data.length': 3 }),
  get('type=invoices', 'invoices', { status: 200, 'data.length': 3 }),
  get('type=invoices&limit=-2', 'a negative limit takes the oldest', { status: 200, 'data.length': 2 }),
  get('type=auth&limit=0', 'none', { status: 200, 'data.length': 0 }),
  get('type=other', 'unknown type', { status: 400 }),
  get('', 'unknown customer', { status: 404 }, 'actv_none'),
  { method: 'GET', path: '/api/pppoe/users/actv_u/activity', actor: null, note: 'signed out', expect: { status: 401 } },
  { method: 'GET', path: '/api/pppoe/users/actv_u/activity', actor: 'viewer', note: 'viewer' },
]);

await seed(`DELETE FROM invoices WHERE id LIKE 'actv%'`);
await seed(`DELETE FROM radpostauth WHERE username = 'actv-user'`);
await seed(`DELETE FROM radacct WHERE username = 'actv-user'`);
await seed(`DELETE FROM pppoe_users WHERE id = 'actv_u'`);
await seed(`DELETE FROM pppoe_profiles WHERE id = 'actv_plan'`);
await finish();
