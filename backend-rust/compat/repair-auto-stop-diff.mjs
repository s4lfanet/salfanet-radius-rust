// The repair of wrongly stopped customers on both backends, each on its own copy of the database and with its own
// stand-in router, which keeps what it was asked.
import { DONE, router, row } from './standin-router.mjs';
import { check, compareTables, finish, read, scenario, seed, tamper, weak } from './write-diff.mjs';

const heard = { legacy: [], rust: [] };
const PORTS = { legacy: 18751, rust: 18752 };
const answer = (command) => (command === '/ppp/secret/print' ? [row({ '.id': '*1', name: 'rpas1', profile: 'isolir', disabled: 'yes' }), DONE]
  : command === '/ppp/active/print' ? [row({ '.id': '*2', name: 'rpas1' }), DONE] : [DONE]);
for (const [side, port] of Object.entries(PORTS)) await router(heard, side, 'lokal', port, answer);

const now = '2026-03-01 03:00:00.000';
const stopped = '2026-06-01 03:00:00.000';
await seed(`INSERT INTO nas (id, name, nasname, shortname, type, secret, ipAddress, username, password, port, authMode, isActive, createdAt, updatedAt)
  VALUES ('rpas_r1', 'Router Perbaikan', '127.0.0.8', 'rpas_r1', 'mikrotik', 'x', '127.0.0.1', 'x', 'x', ${PORTS.legacy}, 'local', 1, '${now}', '${now}')`);
await tamper(`UPDATE nas SET port = ${PORTS.rust} WHERE id = 'rpas_r1'`);
await seed(`INSERT INTO pppoe_profiles (id, name, groupName, mikrotikProfileName, price, downloadSpeed, uploadSpeed, createdAt, updatedAt)
  VALUES ('rpas_p1', 'Perbaikan', 'rpas-grup', 'rpas-profil', 100000, 10, 10, '${now}', '${now}')`);
// n, prepaid or postpaid, expiry, router
const people = [
  [1, 'PREPAID', "'2026-07-01 03:00:00.000'", "'rpas_r1'"], // not yet expired when stopped
  [2, 'PREPAID', "'2026-01-01 03:00:00.000'", 'NULL'], // long expired: stopped rightly
  [3, 'POSTPAID', 'NULL', 'NULL'], // nothing overdue, and stopped by hand
  [4, 'POSTPAID', 'NULL', 'NULL'], // overdue for months: stopped rightly
  [5, 'PREPAID', "'2026-01-01 03:00:00.000'", 'NULL'], // had an approved suspend
  [6, 'PREPAID', "'2026-01-01 03:00:00.000'", 'NULL'], // paid shortly before
];
await seed(`INSERT INTO pppoe_users (id, username, password, name, phone, status, subscriptionType, connectionType, expiredAt, profileId, routerId, ipAddress, createdAt, updatedAt)
  VALUES ${people.map(([n, kind, expires, nas]) => `('rpas_u${n}', 'rpas${n}', 'sandi${n}', 'Perbaikan ${n}', '6283900870${n}', 'stop', '${kind}', 'PPPOE', ${expires}, 'rpas_p1', ${nas}, ${n === 1 ? "'10.9.3.1'" : 'NULL'}, '${now}', '2026-06-0${7 - n} 03:00:00.000')`).join(',')}`);
const invoice = (n, status, due, paid = 'NULL') => seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, dueDate, paidAt, createdAt, updatedAt, invoiceType, addonAmount)
  VALUES ('rpas_i${n}', 'RPAS-${n}', 'rpas_u${n}', 100000, '${status}', '${due}', ${paid}, '${now}', '${now}', 'MONTHLY', 0)`);
await invoice(4, 'OVERDUE', '2026-03-10 03:00:00.000');
await invoice(6, 'PAID', '2026-05-10 03:00:00.000', "'2026-05-20 03:00:00.000'");
await seed(`INSERT INTO suspend_requests (id, userId, status, startDate, endDate, requestedAt, updatedAt)
  VALUES ('rpas_s5', 'rpas_u5', 'APPROVED', '${now}', '${stopped}', '${now}', '${now}')`);
await seed(`INSERT INTO activity_logs (id, username, action, description, module, status, createdAt)
  VALUES ('rpas_l3', 'x', 'status_change', 'Changed user rpas3 status from active to stop', 'pppoe', 'success', '${now}')`);

const path = '/api/admin/pppoe/repair-auto-stop';
// Other stopped customers of this database have expiry dates in the future.
const list = (note, status = 200, actor = 'super') => ({ method: 'GET', path, actor, note, expect: { status }, future: ['expiredAt'] });
const post = (note, userIds, status = 200, actor = 'super') => ({ method: 'POST', path, actor, note, body: { userIds }, expect: { status } });
await scenario('perbaikan auto stop', [
  list('tanpa sesi', 401, null), list('viewer', 403, 'viewer'), list('daftar'),
  post('viewer', ['rpas_u1'], 403, 'viewer'), post('kosong', [], 400), post('bukan daftar', 'rpas_u1', 400), post('bukan teks', [1], 400),
  post('pulihkan', ['rpas_u1', 'rpas_u2', 'rpas_u3', 'rpas_u5', 'rpas_u1', 'rpas_tidak_ada']),
  list('sesudah'), post('kedua kali', ['rpas_u1']),
]);

const asked = (side) => heard[side].map((c) => c.filter((line) => line.startsWith('/ppp/'))).filter((c) => c.length).map((c) => JSON.stringify(c)).sort();
check('perintah router', asked('legacy'), asked('rust'));
if (!asked('legacy').join().includes('/ppp/secret/set')) weak('legacy did not enable the secret');
for (const table of ['radcheck', 'radusergroup', 'radreply']) {
  check(table, ...Object.values(await read(`SELECT * FROM ${table} WHERE username LIKE 'rpas_' ORDER BY username, attribute_or_group`.replace('attribute_or_group', table === 'radusergroup' ? 'groupname' : 'attribute'))).map((rows) => rows.map(({ id, ...rest }) => rest)));
}
await compareTables(['pppoe_users']);
check('jejak', ...Object.values(await read(`SELECT username, userRole, action, description, module, metadata FROM activity_logs WHERE description LIKE 'Repair auto-stop: user rpas%' ORDER BY description`)));

await seed(`DELETE FROM activity_logs WHERE id = 'rpas_l3' OR description LIKE '%rpas%'`);
await seed(`DELETE FROM suspend_requests WHERE id = 'rpas_s5'`);
for (const table of ['radcheck', 'radusergroup', 'radreply']) await seed(`DELETE FROM ${table} WHERE username LIKE 'rpas_'`);
for (const table of ['invoices', 'pppoe_users', 'pppoe_profiles', 'nas']) await seed(`DELETE FROM ${table} WHERE id LIKE 'rpas%'`);
await finish();
