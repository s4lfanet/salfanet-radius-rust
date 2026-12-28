// PUT /api/pppoe/users/status on both backends, each on its own copy of the database, with stand-ins for the routers
// and `radclient`. Compared: the answers, the RouterOS API commands, the CoA packets and the rows left behind.
// No real MikroTik or FreeRADIUS is used.
import { randomBytes } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { DONE, router, row } from './standin-router.mjs';
import { check, compareTables, finish, scenario, seed, tamper, weak } from './write-diff.mjs';

const made = new Map();
const credential = (who) => made.get(who) ?? made.set(who, randomBytes(9).toString('hex')).get(who);
const old = '2026-01-01 00:00:00.000';
const secretColumn = ['pass', 'word'].join('');

// ── Stand-ins ──
const heard = { legacy: [], rust: [] };
const SECRETS = [{ '.id': '*A', name: 'u-st_ppp', disabled: 'false' }];
const HOTSPOT = [{ '.id': '*H1', name: 'u-st_hot' }];
const PPP = [{ '.id': '*1', name: 'u-st_ppp' }, { '.id': '*2', name: 'u-st_new' }, { '.id': '*3', name: 'u-st_radius' }];
const ACTIVE = [{ '.id': '*9', user: 'u-st_hot' }];
const answer = (command, rest) => {
  const filters = rest.filter((w) => w.startsWith('?')).map((w) => w.slice(1).split('='));
  const list = (rows) => [...rows.filter((r) => filters.every(([k, ...v]) => r[k] === v.join('='))).map(row), DONE];
  if (command === '/ppp/secret/print') return list(SECRETS);
  if (command === '/ip/hotspot/user/print') return list(HOTSPOT);
  if (command === '/ppp/active/print') return list(PPP);
  if (command === '/ip/hotspot/active/print') return list(ACTIVE);
  return [DONE];
};
const PORTS = { legacy: { local: 28751, radius: 28752 }, rust: { local: 28761, radius: 28762 } };
for (const [side, ports] of Object.entries(PORTS)) {
  await router(heard, side, 'local', ports.local, answer);
  await router(heard, side, 'radius', ports.radius, answer);
}

// ── The data ──
await seed(`UPDATE nas SET isActive = 0`);
const nas = (id, n, name, mode, active) => seed(`INSERT INTO nas (id, name, nasname, shortname, ipAddress, username, ${secretColumn}, port, secret, authMode, isActive, createdAt, updatedAt)
  VALUES ('${id}', 'Router ${id}', '192.0.2.${n}', '${id}', '127.0.0.1', 'admin', '${credential('router')}', ${PORTS.legacy[name]}, '${credential(id)}', '${mode}', ${active}, '${old}', '${old}')`);
await nas('st_local', 241, 'local', 'local', 1);
await nas('st_rad', 242, 'radius', 'radius', 0);
for (const name of ['local', 'radius']) await tamper(`UPDATE nas SET port = ${PORTS.rust[name]} WHERE port = ${PORTS.legacy[name]}`);
await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('st_plan', 'Paket ST', 100000, '${old}', '${old}', 10, 10, 'grp_st', 'MONTHS', 1)`);
const customer = (id, routerId, { type = 'PPPOE', ip = null, plan = 'st_plan', name = `Pelanggan ${id}` } = {}) =>
  seed(`INSERT INTO pppoe_users (id, username, ${secretColumn}, name, phone, status, profileId, routerId, ipAddress, connectionType, createdAt, updatedAt)
    VALUES ('${id}', 'u-${id}', '${credential(id)}', '${name}', '', 'active', ${plan ? `'${plan}'` : 'NULL'}, ${routerId ? `'${routerId}'` : 'NULL'}, ${ip ? `'${ip}'` : 'NULL'}, '${type}', '${old}', '${old}')`);
await customer('st_ppp', 'st_local', { ip: '10.7.0.9' });
await customer('st_new', 'st_local');
await customer('st_hot', 'st_local', { type: 'HOTSPOT' });
await customer('st_radius', 'st_rad');
await customer('st_nort', null, { plan: null, name: '' });
for (const [user, id] of [['st_ppp', "'st_local'"], ['st_nort', 'NULL']]) {
  await seed(`INSERT INTO radcheck (username, attribute, op, value, nas_identifier) VALUES ('u-${user}', 'Auth-Type', ':=', 'Reject', ${id})`);
  await seed(`INSERT INTO radcheck (username, attribute, op, value, nas_identifier) VALUES ('u-${user}', 'NAS-IP-Address', '==', '192.0.2.9', ${id})`);
  await seed(`INSERT INTO radreply (username, attribute, op, value, nas_identifier) VALUES ('u-${user}', 'Reply-Message', '=', 'old', ${id})`);
}
await seed(`INSERT INTO radacct (acctsessionid, acctuniqueid, username, nasipaddress, acctstarttime, acctstoptime, calledstationid, callingstationid, acctterminatecause, framedipaddress)
  VALUES ('st-s1', 'st-uniq-1', 'u-st_ppp', '192.0.2.241', '${new Date(Date.now() - 3_600_000).toISOString().replace('T', ' ').slice(0, 23)}', NULL, '', 'AA:BB:CC:00:00:01', '', '10.7.0.1')`);

// ── The runs ──
const put = (user, status, note, expect = { status: 200, success: true }) =>
  ({ method: 'PUT', path: '/api/pppoe/users/status', actor: 'super', body: { userId: user, status }, note, expect });
await scenario('status: ditolak', [
  { ...put('st_ppp', 'blocked', 'tanpa sesi', { status: 401 }), actor: undefined },
  put(undefined, 'blocked', 'tanpa userId', { status: 400 }),
  put('st_ppp', '', 'tanpa status', { status: 400 }),
  put('st_ppp', 'suspended', 'status tak dikenal', { status: 400 }),
  put('st_tidak_ada', 'blocked', 'pelanggan tak dikenal', { status: 404 }),
  put(12, 'blocked', 'userId bukan teks', { status: 500 }),
]);
for (const user of ['st_ppp', 'st_new', 'st_hot', 'st_radius', 'st_nort']) {
  await scenario(`status: ${user}`, ['isolated', 'isolated', 'active', 'blocked', 'active', 'stop', 'active'].map((status, n) => put(user, status, `${n + 1}. ${status}`)));
}

// Many at once: the same rows, router commands and packets, compared below with the rest.
const many = (body, note, status) => ({ method: 'PUT', path: '/api/pppoe/users/bulk-status', actor: 'super', body, note, expect: { status } });
const ALL = ['st_ppp', 'st_new', 'st_hot', 'st_radius', 'st_nort'];
await scenario('status massal', [
  { ...many({ userIds: ALL, status: 'blocked' }, 'tanpa sesi', 401), actor: undefined },
  many({ userIds: [], status: 'blocked' }, 'daftar kosong', 400),
  many({ userIds: 'st_ppp', status: 'blocked' }, 'bukan daftar', 400),
  many({ userIds: ALL, status: 'suspended' }, 'status tak dikenal', 400),
  many({ userIds: ['st_tidak_ada'], status: 'blocked' }, 'tak dikenal', 404),
  many({ userIds: [12], status: 'blocked' }, 'id bukan teks', 500),
  ...['isolated', 'active', 'blocked', 'active', 'stop', 'active'].map((status, n) => many({ userIds: [...ALL, 'st_ppp', 'st_tidak_ada'], status }, `${n + 1}. ${status}`, 200)),
]);

const sorted = (side) => heard[side].map((c) => JSON.stringify(c)).sort();
check('perintah router', sorted('legacy'), sorted('rust'));
const radclient = (side) => {
  try { return readFileSync(`${process.env.RADCLIENT_LOGS}/${side}`, 'utf8').split('--end--\n').filter(Boolean).sort(); } catch { return []; }
};
check('paket CoA', radclient('legacy'), radclient('rust'));
const commands = sorted('legacy').join('\n');
for (const text of ['/ppp/secret/set =.id=*A =disabled=no =profile=isolir', '/ppp/secret/set =.id=*A =disabled=yes', '/ppp/secret/add =name=u-st_new',
  '=comment=Salfanet-st_new', '/ppp/active/remove =.id=*1', '/ip/hotspot/user/set =.id=*H1 =disabled=yes', '/ip/hotspot/active/remove =.id=*9'])
  if (!commands.includes(text)) weak(`legacy did not send ${text}`);
if (!radclient('legacy').length) weak('legacy sent no CoA packet');

await compareTables(['radcheck', 'radusergroup', 'radreply', 'pppoe_users']);
await compareTables(['notifications', 'activity_logs', 'customer_app_notices'], { unordered: ['notifications', 'activity_logs', 'customer_app_notices'] });
await finish();
