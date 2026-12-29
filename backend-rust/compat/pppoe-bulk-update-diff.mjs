// PUT /api/pppoe/users/bulk-update on both backends, each on its own copy of the database. Router access is off.
import { check, finish, read, scenario, seed } from './write-diff.mjs';

const old = '2025-02-01 03:00:00.000';
await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('bupd_plan', 'Paket BUPD', 100000, '${old}', '${old}', 20, 10, 'grp_bupd', 'MONTHS', 1)`);
for (const n of [1, 2]) {
  await seed(`INSERT INTO nas (id, name, nasname, shortname, ipAddress, username, password, port, secret, authMode, isActive, createdAt, updatedAt)
    VALUES ('bupd_nas${n}', 'Router BUPD ${n}', '192.0.2.2${n}0', 'bupd${n}', '127.0.0.1', 'x', 'x', 1, 'x', 'radius', 0, '${old}', '${old}')`);
}
const people = [['a', 'active', 'POSTPAID', 'PPPOE', `'bupd_nas1'`, `'10.8.0.1'`], ['b', 'isolated', 'POSTPAID', 'PPPOE', 'NULL', 'NULL'], ['c', 'stop', 'PREPAID', 'HOTSPOT', `'bupd_nas1'`, 'NULL']];
for (const [name, status, subscription, connection, router, address] of people) {
  await seed(`INSERT INTO pppoe_users (id, username, password, name, phone, status, profileId, subscriptionType, postpaidIsolirMode, connectionType, routerId, ipAddress, billingDay, createdAt, updatedAt)
    VALUES ('bupd_${name}', 'bupd-${name}', 'x', 'Massal ${name}', '6283900004', '${status}', 'bupd_plan', '${subscription}', 'PAYMENT_DATE', '${connection}', ${router}, ${address}, 1, '${old}', '${old}')`);
  await seed(`INSERT INTO radcheck (username, attribute, op, value) VALUES ('bupd-${name}', 'Old-Row', ':=', 'x')`);
}

const put = (body, note, expect, actor = 'super') => ({ method: 'PUT', path: '/api/pppoe/users/bulk-update', actor, body, note, expect });
const ids = ['bupd_a', 'bupd_b', 'bupd_c'];
const state = async (label) => {
  for (const [what, sql] of [
    ['customers', `SELECT id, routerId, CAST(billingDay AS CHAR) AS day, CAST(autoIsolationEnabled AS CHAR) AS auto, postpaidIsolirMode AS mode, DATE_FORMAT(expiredAt, '%Y-%m-%d %H:%i') AS expires FROM pppoe_users WHERE id LIKE 'bupd%' ORDER BY id`],
    ['radcheck', `SELECT username, attribute, value, nas_identifier AS nas FROM radcheck WHERE username LIKE 'bupd%' ORDER BY username, attribute`],
    ['radusergroup', `SELECT username, groupname, CAST(priority AS CHAR) AS priority, nas_identifier AS nas FROM radusergroup WHERE username LIKE 'bupd%' ORDER BY username, groupname`],
    ['radreply', `SELECT username, attribute, value, nas_identifier AS nas FROM radreply WHERE username LIKE 'bupd%' ORDER BY username`],
  ]) {
    const rows = await read(sql);
    check(`${label}: ${what}`, rows.legacy, rows.rust);
  }
};

await scenario('bulk update: refused', [
  put({ billingDay: 5 }, 'no ids', { status: 400 }),
  put({ userIds: ids }, 'nothing to change', { status: 400 }),
  put({ userIds: ids, billingDay: 40 }, 'day out of range', { status: 400 }),
  put({ userIds: ids, routerId: 'bupd_none' }, 'unknown router', { status: 404 }),
  put({ userIds: ['bupd_none'], billingDay: 5 }, 'unknown customers', { status: 404 }),
  put({ userIds: ids, billingDay: 5 }, 'viewer', {}, 'viewer'),
  put({ userIds: ids, billingDay: 5 }, 'signed out', { status: 401 }, null),
]);
await scenario('bulk update: day and rule', [put({ userIds: ids, billingDay: '31', autoIsolationEnabled: false, postpaidIsolirMode: 'DUE_DATE' }, 'all three', { status: 200, updated: 3 })]);
await state('after the day');
await scenario('bulk update: router', [put({ userIds: ids, routerId: 'bupd_nas2' }, 'to another router', { status: 200, updated: 3 })]);
await state('after the move');
await scenario('bulk update: no router', [put({ userIds: ids, routerId: null }, 'router taken away', { status: 200, updated: 3 })]);
await state('after removing it');

for (const table of ['radcheck', 'radusergroup', 'radreply']) await seed(`DELETE FROM ${table} WHERE username LIKE 'bupd%'`);
await seed(`DELETE FROM pppoe_users WHERE id LIKE 'bupd%'`);
await seed(`DELETE FROM nas WHERE id LIKE 'bupd%'`);
await seed(`DELETE FROM pppoe_profiles WHERE id = 'bupd_plan'`);
await finish();
