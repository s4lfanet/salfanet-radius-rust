// Moving a router from local sign-in to RADIUS on both backends, each on its own copy of the database. Both
// try the same router address, which refuses the connection.
import { check, finish, read, scenario, seed, weak } from './write-diff.mjs';

const now = '2025-02-01 03:00:00.000';
await seed(`INSERT INTO nas (id, name, nasname, shortname, type, secret, ipAddress, username, password, port, authMode, isActive, createdAt, updatedAt)
  VALUES ('bmig_r1', 'Router Pindah', '127.0.0.3', 'bmig1', 'mikrotik', 'x', '127.0.0.1', 'x', 'x', 1, 'local', 1, '${now}', '${now}'),
         ('bmig_r2', 'Router Sudah', '127.0.0.4', 'bmig2', 'mikrotik', 'x', '127.0.0.1', 'x', 'x', 1, 'radius', 1, '${now}', '${now}')`);
await seed(`INSERT INTO pppoe_profiles (id, name, groupName, price, downloadSpeed, uploadSpeed, rateLimit, createdAt, updatedAt)
  VALUES ('bmig_p1', 'Pindah Satu', 'bmig-satu', 100000, 20, 10, '10M/20M', '${now}', '${now}')`);
const user = (n, status, connection, address) =>
  `('bmig_u${n}', 'bmig${n}', 'sandi${n}', 'Pindah ${n}', '62839008700${n}', '${status}', '${connection}', 'bmig_p1', 'bmig_r1', ${address}, '${now}', '${now}')`;
await seed(`INSERT INTO pppoe_users (id, username, password, name, phone, status, connectionType, profileId, routerId, ipAddress, createdAt, updatedAt)
  VALUES ${[
    user(1, 'active', 'PPPOE', "'10.9.1.1'"),
    user(2, 'isolated', 'PPPOE', 'NULL'),
    user(3, 'blocked', 'PPPOE', 'NULL'),
    user(4, 'active', 'HOTSPOT', 'NULL'),
  ].join(',')}`);
await seed(`INSERT INTO radcheck (username, attribute, op, value, nas_identifier)
  VALUES ('bmig3', 'Cleartext-Password', ':=', 'lama', 'bmig_r1')`);

const path = '/api/pppoe/users/bulk-migrate-radius';
const step = (note, body, status, actor = 'super') => ({ method: 'POST', path, actor, body, note, expect: { status } });
await scenario('migrate', [
  step('no router named', {}, 400),
  step('unknown router', { routerId: 'bmig_none' }, 404),
  step('already on RADIUS', { routerId: 'bmig_r2' }, 200),
  step('viewer', { routerId: 'bmig_r1' }, 403, 'viewer'),
  step('signed out', { routerId: 'bmig_r1' }, 401, null),
  step('local router', { routerId: 'bmig_r1' }, 200),
  step('once more', { routerId: 'bmig_r1' }, 200),
]);

for (const table of ['radcheck', 'radusergroup', 'radreply']) {
  const rows = await read(`SELECT username, ${table === 'radusergroup' ? 'groupname, CAST(priority AS CHAR) AS p' : 'attribute, value'}, nas_identifier
    FROM ${table} WHERE username LIKE 'bmig%' ORDER BY username, 2`);
  check(table, rows.legacy, rows.rust);
  if (!rows.legacy.length) weak(`${table}: nothing written`);
}
const groups = await read(`SELECT groupname, attribute, value FROM radgroupreply WHERE groupname LIKE 'bmig-%' ORDER BY groupname, attribute`);
check('packages', groups.legacy, groups.rust);
const routers = await read(`SELECT id, CAST(authMode AS CHAR) AS mode FROM nas WHERE id LIKE 'bmig%' ORDER BY id`);
check('router mode', routers.legacy, routers.rust);

for (const table of ['radcheck', 'radusergroup', 'radreply', 'radacct']) await seed(`DELETE FROM ${table} WHERE username LIKE 'bmig%'`);
await seed(`DELETE FROM radgroupreply WHERE groupname LIKE 'bmig-%'`);
for (const table of ['pppoe_users', 'pppoe_profiles', 'nas']) await seed(`DELETE FROM ${table} WHERE id LIKE 'bmig%'`);
await finish();
