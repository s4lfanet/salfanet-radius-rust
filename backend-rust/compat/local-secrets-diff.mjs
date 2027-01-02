// PPP secrets of local-mode routers on both backends, each on its own copy of the database and with its own
// stand-in router, which keeps what it was asked.
import { DONE, router, row } from './standin-router.mjs';
import { check, finish, read, scenario, seed, tamper, weak } from './write-diff.mjs';

const heard = { legacy: [], rust: [] };
const rows = [row({ '.id': '*1', name: 'lsec1', profile: 'default', disabled: 'no' }), row({ '.id': '*9', name: 'lain', profile: 'default' })];
const PORTS = { legacy: 18741, rust: 18742 };
for (const [side, port] of Object.entries(PORTS))
  await router(heard, side, 'lokal', port, (command) => (command === '/ppp/secret/print' ? [...rows, DONE] : [DONE]));

// Only the routers of this script are asked; the others are switched off until the end.
const { legacy: active } = await read(`SELECT id FROM nas WHERE isActive = 1`);
await seed(`UPDATE nas SET isActive = 0`);
const now = '2025-02-01 03:00:00.000';
const nas = (id, name, address, port, mode) =>
  `('${id}', '${name}', '${address}', '${id}', 'mikrotik', 'x', '127.0.0.1', 'x', 'x', ${port}, '${mode}', 1, '${now}', '${now}')`;
const columns = 'id, name, nasname, shortname, type, secret, ipAddress, username, password, port, authMode, isActive, createdAt, updatedAt';
await seed(`INSERT INTO nas (${columns}) VALUES ${nas('lsec_r1', 'Router Lokal', '127.0.0.5', 1, 'local')},
  ${nas('lsec_r2', 'Router Mati', '127.0.0.6', 1, 'local')}, ${nas('lsec_r3', 'Router Radius', '127.0.0.7', 1, 'radius')}`);
// The same row with a different port on each side: each backend has its own router.
await seed(`UPDATE nas SET port = ${PORTS.legacy} WHERE id IN ('lsec_r1', 'lsec_r3')`);
await tamper(`UPDATE nas SET port = ${PORTS.rust} WHERE id IN ('lsec_r1', 'lsec_r3')`);
await seed(`INSERT INTO pppoe_profiles (id, name, groupName, mikrotikProfileName, price, downloadSpeed, uploadSpeed, createdAt, updatedAt)
  VALUES ('lsec_p1', 'Lokal Satu', 'lsec-grup', 'lsec-profil', 100000, 10, 10, '${now}', '${now}')`);
const user = (n, status, routerId) =>
  `('lsec_u${n}', 'lsec${n}', 'sandi${n}', 'Lokal ${n}', '62839008600${n}', '${status}', 'PPPOE', 'lsec_p1', ${routerId}, '${now}', '${now}')`;
await seed(`INSERT INTO pppoe_users (id, username, password, name, phone, status, connectionType, profileId, routerId, createdAt, updatedAt)
  VALUES ${[
    user(1, 'active', "'lsec_r1'"),
    user(2, 'isolated', "'lsec_r1'"),
    user(3, 'stop', "'lsec_r1'"),
    user(4, 'active', "'lsec_r2'"),
    user(5, 'active', "'lsec_r3'"),
    user(6, 'active', 'NULL'),
  ].join(',')}`);

const step = (note, method, path, body, status, actor = 'super') => ({ method, path: `/api/pppoe/users/${path}`, actor, body, note, expect: { status } });
// The text of a failed connection differs between the two libraries.
const masked = (note, ...rest) => ({ ...step(note, ...rest), statusOnly: true });
await scenario('secret', [
  step('what is missing', 'GET', 'sync-check', undefined, 200),
  step('viewer may not look', 'GET', 'sync-check', undefined, 403, 'viewer'),
  step('viewer may not add', 'POST', 'sync-check', { usernames: ['lsec2'] }, 403, 'viewer'),
  step('nothing named', 'POST', 'sync-check', { usernames: [] }, 400),
  step('add them', 'POST', 'sync-check', { usernames: ['lsec2', 'lsec3', 'lsec5', 'lsec6', 'lsec_none'] }, 200),
  masked('router that does not answer', 'POST', 'sync-check', { usernames: ['lsec4'] }, 200),
  step('one router', 'POST', 'migrate-local-auth', { routerId: 'lsec_r1' }, 200),
  step('all routers', 'POST', 'migrate-local-auth', {}, 200),
  step('radius router is left alone', 'POST', 'migrate-local-auth', { routerId: 'lsec_r3' }, 200),
  step('signed out', 'POST', 'migrate-local-auth', {}, 401, null),
]);
const asked = (side) => heard[side].map((connection) => connection.filter((line) => !line.startsWith('/login')));
check('router commands', asked('legacy'), asked('rust'));
if (!heard.legacy.some((c) => c.some((line) => line.startsWith('/ppp/secret/add')))) weak('no secret was added');

await seed(`DELETE FROM pppoe_users WHERE id LIKE 'lsec%'`);
for (const table of ['pppoe_profiles', 'nas']) await seed(`DELETE FROM ${table} WHERE id LIKE 'lsec%'`);
if (active.length) await seed(`UPDATE nas SET isActive = 1 WHERE id IN (${active.map(({ id }) => `'${id}'`).join(',')})`);
await finish();
