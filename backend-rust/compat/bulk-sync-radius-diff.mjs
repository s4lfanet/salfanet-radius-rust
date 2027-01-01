// Re-sync of all RADIUS rows on both backends, each on its own copy of the database. Both try the same
// router address, which refuses the connection.
import { compareTables, finish, read, check, scenario, seed, weak } from './write-diff.mjs';

const now = '2025-02-01 03:00:00.000';
await seed(`INSERT INTO nas (id, name, nasname, shortname, type, secret, ipAddress, username, password, port, authMode, isActive, createdAt, updatedAt)
  VALUES ('bsyn_r1', 'Router Sync', '127.0.0.1', 'bsyn1', 'mikrotik', 'x', '127.0.0.1', 'x', 'x', 1, 'radius', 1, '${now}', '${now}'),
         ('bsyn_r2', 'Router Lokal', '127.0.0.2', 'bsyn2', 'mikrotik', 'x', '127.0.0.1', 'x', 'x', 1, 'local', 1, '${now}', '${now}')`);
await seed(`INSERT INTO pppoe_profiles (id, name, groupName, price, downloadSpeed, uploadSpeed, rateLimit, radiusPoolName, createdAt, updatedAt)
  VALUES ('bsyn_p1', 'Sync Satu', 'bsyn-satu', 100000, 20, 10, '10M/20M', NULL, '${now}', '${now}'),
         ('bsyn_p2', 'Sync Dua', 'bsyn-dua', 100000, 30, 30, '', 'bsyn-tidak-ada', '${now}', '${now}')`);
await seed(`INSERT INTO radgroupreply (groupname, attribute, op, value)
  VALUES ('bsyn-dua', 'Mikrotik-Rate-Limit', ':=', '1M/1M'), ('bsyn-dua', 'Pool-Name', ':=', 'bsyn-lama')`);
const user = (n, router, profile, status, address) =>
  `('bsyn_u${n}', 'bsyn${n}', 'sandi${n}', 'Sync ${n}', '62839008800${n}', '${status}', 'PPPOE', '${profile}', ${router}, ${address}, '${now}', '${now}')`;
await seed(`INSERT INTO pppoe_users (id, username, password, name, phone, status, connectionType, profileId, routerId, ipAddress, createdAt, updatedAt)
  VALUES ${[
    user(1, "'bsyn_r1'", 'bsyn_p1', 'active', "'10.9.0.1'"),
    user(2, "'bsyn_r1'", 'bsyn_p2', 'isolated', 'NULL'),
    user(3, "'bsyn_r2'", 'bsyn_p1', 'stop', 'NULL'),
    user(4, 'NULL', 'bsyn_p2', 'active', 'NULL'),
  ].join(',')}`);
await seed(`INSERT INTO radcheck (username, attribute, op, value, nas_identifier)
  VALUES ('bsyn1', 'Cleartext-Password', ':=', 'lama', 'bsyn_r1'), ('bsyn3', 'Cleartext-Password', ':=', 'lama', 'bsyn_r2')`);

const path = '/api/pppoe/users/bulk-sync-radius';
const step = (note, body, status, actor = 'super') => ({ method: 'POST', path, actor, body, note, expect: { status } });
await scenario('one router', [
  step('router in radius mode', { routerId: 'bsyn_r1' }, 200),
  step('router in local mode', { routerId: 'bsyn_r2' }, 200),
  step('unknown router', { routerId: 'bsyn_none' }, 200),
  step('viewer', { routerId: 'bsyn_r1' }, 403, 'viewer'),
  step('signed out', {}, 401, null),
]);
// Every other router of the fixtures is pointed at the refusing port as well, so none is waited for.
await seed(`UPDATE nas SET ipAddress = '127.0.0.1', port = 1`);
await scenario('all routers', [step('everything', {}, 200)]);

for (const table of ['radcheck', 'radusergroup', 'radreply']) {
  const rows = await read(`SELECT username, ${table === 'radusergroup' ? 'groupname, CAST(priority AS CHAR) AS p' : 'attribute, value'}, nas_identifier
    FROM ${table} WHERE username LIKE 'bsyn%' ORDER BY username, 2`);
  check(table, rows.legacy, rows.rust);
  if (!rows.legacy.length) weak(`${table}: nothing written`);
}
const groups = await read(`SELECT groupname, attribute, value FROM radgroupreply WHERE groupname LIKE 'bsyn-%' ORDER BY groupname, attribute`);
check('packages', groups.legacy, groups.rust);
const marked = await read(`SELECT username, CAST(syncedToRadius AS CHAR) AS synced FROM pppoe_users WHERE username LIKE 'bsyn%' ORDER BY username`);
check('marked synced', marked.legacy, marked.rust);

for (const table of ['radcheck', 'radusergroup', 'radreply']) await seed(`DELETE FROM ${table} WHERE username LIKE 'bsyn%'`);
await seed(`DELETE FROM radgroupreply WHERE groupname LIKE 'bsyn-%'`);
for (const table of ['pppoe_users', 'pppoe_profiles', 'nas']) await seed(`DELETE FROM ${table} WHERE id LIKE 'bsyn%'`);
await finish();
