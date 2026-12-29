// PATCH /api/pppoe/installers/{id} and the technician import on both backends, two databases.
import { check, finish, read, scenario, seed } from './write-diff.mjs';

const old = '2025-02-01 03:00:00.000';
await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('imng_plan', 'Paket IMNG', 100000, '${old}', '${old}', 20, 10, 'grp_imng', 'MONTHS', 1)`);
for (const n of [1, 2]) {
  await seed(`INSERT INTO technicians (id, name, phoneNumber, createdAt, updatedAt) VALUES ('imng_t${n}', 'Teknisi IMNG ${n}', '6283900001${n}', '${old}', '${old}')`);
}
for (const [id, name] of [['imng_a', 'IMNG Satu'], ['imng_b', 'IMNG Dua'], ['imng_c', 'Teknisi IMNG 2']]) {
  await seed(`INSERT INTO installers (id, name, createdAt, updatedAt) VALUES ('${id}', '${name}', '${old}', '${old}')`);
}
for (const [n, tech, installer] of [[1, `'imng_t1'`, 'NULL'], [2, `'imng_t1'`, 'NULL'], [3, `'imng_t2'`, 'NULL'], [4, `'imng_t2'`, `'imng_a'`], [5, 'NULL', 'NULL']]) {
  await seed(`INSERT INTO pppoe_users (id, username, password, name, phone, status, profileId, subscriptionType, postpaidIsolirMode, connectionType, registered_by_technician_id, installer_id, createdAt, updatedAt)
    VALUES ('imng_u${n}', 'imng-${n}', 'x', 'Pelanggan ${n}', '62839000', 'active', 'imng_plan', 'PREPAID', 'DUE_DATE', 'PPPOE', ${tech}, ${installer}, '${old}', '${old}')`);
}

const patch = (id, body, note, expect, actor = 'super') => ({ method: 'PATCH', path: `/api/pppoe/installers/${id}`, actor, body, note, expect });
await scenario('installer: refused', [
  patch('imng_none', { name: 'x' }, 'unknown', { status: 404 }),
  patch('imng_a', { name: '  ' }, 'empty name', { status: 400 }),
  patch('imng_a', { name: null }, 'null name', { status: 400 }),
  patch('imng_a', { name: 'x'.repeat(101) }, 'long name', { status: 400 }),
  patch('imng_a', { name: 'IMNG Dua' }, 'taken', { status: 409 }),
  patch('imng_a', {}, 'nothing', { status: 200, 'installer.name': 'IMNG Satu' }),
  patch('imng_a', { name: 'y' }, 'viewer', {}, 'viewer'),
  patch('imng_a', { name: 'y' }, 'signed out', { status: 401 }, null),
]);
await scenario('installer: changed', [
  patch('imng_a', { name: '  IMNG   Baru ', isActive: false }, 'renamed and off', { status: 200, 'installer.name': 'IMNG Baru', 'installer.customerCount': 1 }),
  patch('imng_a', { isActive: true }, 'on again', { status: 200, 'installer.isActive': true }),
]);
const api = '/api/pppoe/installers/import-technicians';
await scenario('technician import', [
  { method: 'GET', path: api, actor: 'super', note: 'waiting', expect: { status: 200 } },
  { method: 'POST', path: api, actor: 'super', note: 'import', expect: { status: 200 } },
  { method: 'GET', path: api, actor: 'super', note: 'after', expect: { status: 200 } },
]);
for (const [what, sql] of [
  ['customers', `SELECT u.id, i.name AS installer, i.technician_id AS tech FROM pppoe_users u LEFT JOIN installers i ON i.id = u.installer_id WHERE u.id LIKE 'imng%' ORDER BY u.id`],
  ['installers', `SELECT name, technician_id AS tech, CAST(isActive AS CHAR) AS active FROM installers WHERE name LIKE '%IMNG%' ORDER BY name`],
  ['log', `SELECT action, description FROM activity_logs WHERE action IN ('UPDATE_INSTALLER', 'IMPORT_INSTALLERS') ORDER BY action, description`],
]) {
  const rows = await read(sql);
  check(what, rows.legacy, rows.rust);
}

await seed(`DELETE FROM pppoe_users WHERE id LIKE 'imng%'`);
await seed(`DELETE FROM installers WHERE name LIKE '%IMNG%'`);
await seed(`DELETE FROM technicians WHERE id LIKE 'imng%'`);
await seed(`DELETE FROM pppoe_profiles WHERE id = 'imng_plan'`);
await finish();
