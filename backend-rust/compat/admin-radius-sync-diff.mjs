// The admin RADIUS sync routes on both backends, each on its own copy of the database.
import { readFileSync } from 'node:fs';
import { check, finish, read, scenario, seed } from './write-diff.mjs';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));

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
]);

// The sync itself is not compared with the legacy route: it writes 50 customers at once, and on this database
// many of them fail with a deadlock, a different set each run. The Rust result is checked against what is expected.
const response = await fetch('http://127.0.0.1:3102/api/admin/pppoe/sync-all-radius', {
  method: 'POST',
  headers: { cookie: `next-auth.session-token=${fixtures.tokens.admin.super}` },
});
const answer = await response.json();
check('everyone synced', [response.status, answer.synced === answer.totalUsers, answer.failed], [200, true, 0]);
const rows = async (sql) => (await read(sql)).rust;
check('sign-in rows', await rows(`SELECT username, value, nas_identifier FROM radcheck WHERE username LIKE 'arsy_' ORDER BY username`), [
  { username: 'arsy1', value: 'sandi1', nas_identifier: nas.id },
  { username: 'arsy2', value: 'sandi2', nas_identifier: null },
  { username: 'arsy3', value: 'sandi3', nas_identifier: null },
]);
check('groups', await rows(`SELECT username, groupname FROM radusergroup WHERE username LIKE 'arsy_' ORDER BY username`), [
  { username: 'arsy1', groupname: 'arsy-grup' },
  { username: 'arsy2', groupname: 'arsy-grup' },
  { username: 'arsy3', groupname: 'isolir' },
]);
check('fixed address', await rows(`SELECT username, value FROM radreply WHERE username LIKE 'arsy_'`), [
  { username: 'arsy1', value: '10.9.2.1' },
]);

for (const table of ['radcheck', 'radusergroup', 'radreply']) await seed(`DELETE FROM ${table} WHERE username LIKE 'arsy%'`);
await seed(`DELETE FROM radius_sync_queue WHERE id LIKE 'arsy%'`);
await seed(`DELETE FROM pppoe_users WHERE id LIKE 'arsy%'`);
await seed(`DELETE FROM pppoe_profiles WHERE id LIKE 'arsy%'`);
await finish();
