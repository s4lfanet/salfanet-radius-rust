// The admin RADIUS sync routes on both backends, each on its own copy of the database.
import { check, finish, read, scenario, seed, weak } from './write-diff.mjs';

const now = '2025-02-01 03:00:00.000';
await seed(`INSERT INTO pppoe_profiles (id, name, groupName, price, downloadSpeed, uploadSpeed, createdAt, updatedAt)
  VALUES ('arsy_p1', 'Admin Sync', 'arsy-grup', 100000, 10, 10, '${now}', '${now}')`);
const user = (n, status, router, address) =>
  `('arsy_u${n}', 'arsy${n}', 'sandi${n}', 'Admin ${n}', '62839008500${n}', '${status}', 'PPPOE', 'arsy_p1', ${router}, ${address}, '${now}', '${now}')`;
const [nas] = (await read('SELECT id FROM nas ORDER BY id LIMIT 1')).legacy;
await seed(`INSERT INTO pppoe_users (id, username, password, name, phone, status, connectionType, profileId, routerId, ipAddress, createdAt, updatedAt)
  VALUES ${[
    user(1, 'active', `'${nas.id}'`, "'10.9.2.1'"),
    user(2, 'active', 'NULL', 'NULL'),
    user(3, 'isolated', 'NULL', 'NULL'),
    user(4, 'stop', 'NULL', 'NULL'),
  ].join(',')}`);
await seed(`INSERT INTO radcheck (username, attribute, op, value) VALUES ('arsy2', 'Cleartext-Password', ':=', 'lama'),
  ('arsy_yatim', 'Cleartext-Password', ':=', 'x'), ('arsy_antre', 'Cleartext-Password', ':=', 'x')`);
const entry = (n, username, type, status) =>
  `('arsy_q${n}', 'arsy_u${n}', '${username}', '${type}', '${status}', 2, 5, 'gagal', '${now}', '${now}', '2025-02-01 0${n}:00:00.000')`;
await seed(`INSERT INTO radius_sync_queue (id, pppoe_user_id, username, sync_type, status, retry_count, max_retries, last_error, next_retry_at, created_at, updated_at)
  VALUES ${[entry(1, 'arsy1', 'full', 'FAILED'), entry(2, 'arsy2', 'full', 'DEAD'), entry(3, 'arsy_antre', 'delete', 'PENDING')].join(',')}`);

const path = '/api/admin/pppoe/radius-sync';
const step = (note, method, url, body, status, actor = 'super') => ({ method, path: url, actor, body, note, expect: { status } });
await scenario('admin radius', [
  step('failed syncs', 'GET', path, undefined, 200),
  step('drift report', 'GET', `${path}?action=reconcile`, undefined, 200),
  step('viewer', 'GET', path, undefined, 403, 'viewer'),
  step('signed out', 'GET', path, undefined, 401, null),
  step('no entry named', 'POST', path, {}, 400),
  step('unknown entry', 'POST', path, { queueId: 'arsy_none' }, 500),
  step('retry', 'POST', path, { queueId: 'arsy_q2' }, 200),
  step('after the retry', 'GET', path, undefined, 200),
  step('viewer may not sync', 'POST', '/api/admin/pppoe/sync-all-radius', {}, 403, 'viewer'),
  step('sync all', 'POST', '/api/admin/pppoe/sync-all-radius', {}, 200),
]);

// Active customers come out the same on both sides.
for (const table of ['radcheck', 'radusergroup', 'radreply']) {
  const rows = await read(`SELECT username, ${table === 'radusergroup' ? 'groupname, CAST(priority AS CHAR) AS p' : 'attribute, value'}, nas_identifier
    FROM ${table} WHERE username IN ('arsy1', 'arsy2') ORDER BY username, 2`);
  check(table, rows.legacy, rows.rust);
  if (!rows.legacy.length) weak(`${table}: nothing written`);
}
// On purpose not the same: the legacy route lets a stopped customer sign in again and lifts isolation.
const others = await read(`SELECT c.username, g.groupname FROM radcheck c LEFT JOIN radusergroup g ON g.username = c.username
  WHERE c.username IN ('arsy3', 'arsy4') ORDER BY c.username`);
check('legacy restores everyone', others.legacy, [{ username: 'arsy3', groupname: 'arsy-grup' }, { username: 'arsy4', groupname: 'arsy-grup' }]);
check('rust keeps them out', others.rust, [{ username: 'arsy3', groupname: 'isolir' }]);

for (const table of ['radcheck', 'radusergroup', 'radreply']) await seed(`DELETE FROM ${table} WHERE username LIKE 'arsy%'`);
await seed(`DELETE FROM radius_sync_queue WHERE id LIKE 'arsy%'`);
await seed(`DELETE FROM pppoe_users WHERE id LIKE 'arsy%'`);
await seed(`DELETE FROM pppoe_profiles WHERE id LIKE 'arsy%'`);
await finish();
