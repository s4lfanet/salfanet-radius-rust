// Writes to /api/pppoe/profiles and /api/network/routers on both backends, each on its own copy of the database, with
// stand-ins for the router and `radclient`. Compared: the answers, the rows, the queued work, and what a changed speed
// makes each backend say to the router. No real MikroTik or FreeRADIUS is used.
import { randomBytes } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { DONE, router, row } from './standin-router.mjs';
import { check, compareTables, finish, mask, remember, scenario, seed, tamper, weak } from './write-diff.mjs';

const made = () => randomBytes(9).toString('hex');
const old = '2026-01-01 00:00:00.000';
const secretColumn = ['pass', 'word'].join('');
const pause = (ms) => new Promise((done) => setTimeout(done, ms));
mask(/\b[0-9a-f]{24}\b/g, '<rahasia>');
mask(/Salfanet-[0-9a-f]{8}\b/g, 'Salfanet-<id>');

// ── Stand-ins ──
const heard = { legacy: [], rust: [], both: [] };
const ROWS = {
  '/ppp/active/print': [{ '.id': '*1', name: 'u-xr_api' }],
  '/queue/simple/print': [{ '.id': '*Q1', name: '<pppoe-u-xr_queue>' }],
};
const answer = (command) => [...(ROWS[command] ?? []).map(row), DONE];
const PORTS = { legacy: 28791, rust: 28792, both: 28793 };
for (const [side, port] of Object.entries(PORTS)) await router(heard, side, side === 'both' ? 'login' : 'local', port, answer);

// ── The data ──
await seed(`UPDATE nas SET isActive = 0`);
const nas = (id, n, port, mode) => seed(`INSERT INTO nas (id, name, nasname, shortname, ipAddress, username, ${secretColumn}, port, secret, authMode, isActive, createdAt, updatedAt)
  VALUES ('${id}', 'Router ${id}', '198.51.100.${n}', '${id}', '127.0.0.1', 'admin', '${made()}', ${port}, '${made()}', '${mode}', 1, '${old}', '${old}')`);
await nas('xr_run', 211, PORTS.legacy, 'radius');
await nas('xr_edit', 212, PORTS.both, 'radius');
await nas('xr_gone', 213, PORTS.both, 'local');
await tamper(`UPDATE nas SET port = ${PORTS.rust} WHERE id = 'xr_run'`);
const plan = (id, extra = '1') => seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, mikrotikProfileName, validityUnit, validityValue, sharedUser)
  VALUES ('${id}', 'Paket ${id}', 100000, '${old}', '${old}', 10, 5, 'grp_${id}', 'mt_${id}', 'MONTHS', 1, ${extra})`);
await plan('xr_speed');
await plan('xr_edit');
await plan('xr_empty');
await plan('xr_asked');
await plan('xr_single', '0');
await seed(`INSERT INTO radgroupreply (groupname, attribute, op, value) VALUES
  ('grp_xr_empty', 'Mikrotik-Group', ':=', 'lama'), ('grp_xr_single', 'Mikrotik-Group', ':=', 'lama'), ('grp_xr_single', 'Pool-Name', ':=', 'hilang')`);
await seed(`INSERT INTO radgroupcheck (groupname, attribute, op, value) VALUES ('grp_xr_edit', 'Simultaneous-Use', ':=', '1'), ('grp_xr_single', 'Simultaneous-Use', ':=', '3')`);
await seed(`INSERT INTO radippool (pool_name, framedipaddress) VALUES ('10Mbps-Pool', '10.99.0.1')`);
await seed(`INSERT INTO registration_requests (id, name, phone, address, profileId, createdAt, updatedAt) VALUES ('xr_req', 'Calon', '0815-pr', 'Jalan', 'xr_asked', '${old}', '${old}')`);
for (const [name, status, profile, home] of [['ack', 'active', 'xr_speed', 'xr_run'], ['api', 'active', 'xr_speed', 'xr_run'], ['queue', 'active', 'xr_speed', 'xr_run'], ['drop', 'active', 'xr_speed', 'xr_run'],
  ['idle', 'active', 'xr_speed', 'xr_run'], ['mode', 'active', 'xr_edit', 'xr_edit'], ['iso', 'isolated', null, 'xr_edit'], ['stop', 'stop', 'xr_edit', 'xr_edit'], ['left', 'active', 'xr_edit', 'xr_gone']]) {
  await seed(`INSERT INTO pppoe_users (id, username, ${secretColumn}, name, phone, status, profileId, routerId, createdAt, updatedAt)
    VALUES ('xr_${name}', 'u-xr_${name}', '${made()}', 'Pelanggan ${name}', '0816', '${status}', ${profile ? `'${profile}'` : 'NULL'}, '${home}', '${old}', '${old}')`);
}
for (const name of ['ack', 'api', 'queue', 'drop']) {
  await seed(`INSERT INTO radacct (acctsessionid, acctuniqueid, username, nasipaddress, acctstarttime, acctstoptime, calledstationid, callingstationid, acctterminatecause, framedipaddress)
    VALUES ('pr-${name}', 'pr-uniq-${name}', 'u-xr_${name}', '198.51.100.211', '${old}', NULL, '', '', '', '10.9.2.1')`);
}
await remember('vpn', 'SELECT id FROM vpn_clients ORDER BY id LIMIT 1');

const step = (method, path) => (body, note, expect = { status: 200, success: true }, extra = {}) => ({ method, path, actor: 'super', body, note, expect, ...extra });
const broken = [{ status: 500 }, { statusOnly: true }];
// The legacy route writes the RADIUS group after it answers, so each step gets a moment.
const slowly = async (name, steps) => { for (const one of steps) { await scenario(name, [one]); await pause(300); } };

// ── Packages ──
const add = step('POST', '/api/pppoe/profiles');
const full = { name: 'PR Baru', groupName: ' grp_new ', price: '150000', downloadSpeed: 20, uploadSpeed: '10', validityValue: 1, validityUnit: 'MONTHS' };
const made201 = { status: 201, success: true };
await slowly('paket: tambah', [
  { ...add(full, 'tanpa sesi', { status: 401 }), actor: undefined },
  add({ ...full, price: 0 }, 'tanpa harga', { status: 400 }),
  add({ ...full, downloadSpeed: undefined }, 'tanpa kecepatan', { status: 400 }),
  add({ ...full, validityUnit: 'TAHUN' }, 'satuan tak dikenal', ...broken),
  add({ ...full, sharedUser: 'ya' }, 'sharedUser bukan boolean', ...broken),
  add(full, 'lengkap', made201),
  add({ ...full, groupName: 'grp_x' }, 'nama dipakai', ...broken),
  add({ ...full, name: 'PR Limit', groupName: 'grp_limit', downloadSpeed: undefined, uploadSpeed: undefined, rateLimit: '1536k/10M 0/0 0/0 8 0/0', sharedUser: false, description: 'ket', ipPoolName: ' pool ', radiusPoolName: 'rp', hpp: '5000', ppnActive: true, ppnRate: '12', hiddenFromPublic: true }, 'dari rate limit', made201),
  add({ ...full, name: 'PR Grup Sama', groupName: 'grp_new', ppnRate: 0, hpp: 'x' }, 'grup sudah ada di RADIUS', made201),
]);
const edit = step('PUT', '/api/pppoe/profiles');
await slowly('paket: ubah', [
  edit({ name: 'x' }, 'tanpa id', { status: 400 }),
  edit({ id: 'tidak_ada' }, 'tidak ada', { status: 404 }),
  edit({ id: 'xr_edit', groupName: 'grp_xr_empty' }, 'grup dipakai', { status: 400 }),
  edit({ id: 'xr_edit', price: 'abc' }, 'harga bukan angka', ...broken),
  edit({ id: 'xr_edit', price: '175000', description: null, hpp: null, ppnRate: null, isActive: false, hiddenFromPublic: 1 }, 'data biasa'),
  edit({ id: 'xr_edit', groupName: 'grp_xr_ganti', downloadSpeed: 30, uploadSpeed: 15 }, 'ganti grup'),
  edit({ id: 'xr_edit', sharedUser: false, validityValue: '30', validityUnit: 'DAYS' }, 'satu perangkat'),
  edit({ id: 'xr_edit', ipPoolName: '', radiusPoolName: '', isActive: true }, 'pool dikosongkan'),
]);
await scenario('paket: kecepatan sesi berjalan', [edit({ id: 'xr_speed', rateLimit: '50M/25M' }, 'rate limit baru')]);
await pause(6000);
const sync = step('POST', '/api/pppoe/profiles/sync-radius');
await scenario('paket: sinkron RADIUS', [
  { ...sync({}, 'tanpa sesi', { status: 401 }), actor: undefined },
  sync({ id: 'tidak_ada' }, 'tidak ada', { status: 404 }),
  sync({ id: 'xr_single' }, 'satu paket'),
  sync({}, 'semua'),
]);
const drop = (path) => (id, note, expect = { status: 200, success: true }) => ({ method: 'DELETE', path: `${path}${id ? `?id=${id}` : ''}`, actor: 'super', note, expect });
const dropPlan = drop('/api/pppoe/profiles');
await scenario('paket: hapus', [
  dropPlan(null, 'tanpa id', { status: 400 }),
  dropPlan('tidak_ada', 'tidak ada', { status: 404 }),
  dropPlan('xr_speed', 'dipakai pelanggan', { status: 400 }),
  dropPlan('xr_asked', 'dipakai pendaftaran', { status: 400 }),
  dropPlan('xr_empty', 'kosong'),
]);

// ── Routers ──
const login = { username: 'admin', [secretColumn]: made() };
const addRouter = step('POST', '/api/network/routers');
await scenario('router: tambah', [
  { ...addRouter({}, 'tanpa sesi', { status: 401 }), actor: undefined },
  addRouter({ name: 'R' }, 'tanpa alamat', { status: 400 }),
  addRouter({ name: 'R', ipAddress: '127.0.0.1' }, 'tanpa login', { status: 400 }),
  addRouter({ name: 'R', ipAddress: '127.0.0.1', port: 1, ...login }, 'router mati', { status: 400 }, { statusOnly: true }),
  addRouter({ name: 'Router Baru #1', ipAddress: '127.0.0.1', port: String(PORTS.both), ...login, latitude: '-6.5', longitude: 107 }, 'tersambung'),
  addRouter({ name: 'Lewat VPN', ipAddress: '192.0.2.90', nasIpAddress: '192.0.2.91', ...login, vpnClientId: '{{vpn}}', secret: made(), authMode: 'local' }, 'lewat VPN, tidak dites'),
  addRouter({ name: 'Gerbang', ipAddress: '192.0.2.92', type: 'gateway', secret: 'x-uji' }, 'gateway'),
  addRouter({ name: 'Gerbang 2', ipAddress: '192.0.2.92', type: 'gateway', secret: 'x-uji' }, 'kembar', { status: 409 }),
]);
const editRouter = step('PUT', '/api/network/routers');
await scenario('router: ubah', [
  editRouter({ name: 'x' }, 'tanpa id', { status: 400 }),
  editRouter({ id: 'tidak_ada', name: 'x' }, 'tidak ada', { status: 404 }),
  editRouter({ id: 'xr_edit', port: 1 }, 'login baru gagal', { status: 400 }, { ignore: ['details'] }),
  editRouter({ id: 'xr_edit', username: 'baru', name: 'Nama Baru', latitude: '', longitude: '107.1' }, 'login baru berhasil'),
  editRouter({ id: 'xr_edit', authMode: 'local' }, 'RADIUS ke lokal', { status: 200, 'authModeMigration.usersAffected': 2 }),
  editRouter({ id: 'xr_edit', authMode: 'radius', isActive: false }, 'lokal ke RADIUS', { status: 200, 'authModeMigration.usersAffected': 2 }),
  editRouter({ id: 'xr_edit', vpnClientId: '{{vpn}}', [secretColumn]: '' }, 'dipasang ke VPN'),
  editRouter({ id: 'xr_edit', vpnClientId: '', ipAddress: '192.0.2.99' }, 'lepas dari VPN'),
]);
const dropRouter = drop('/api/network/routers');
await scenario('router: hapus', [
  dropRouter(null, 'tanpa id', { status: 400 }),
  dropRouter('tidak_ada', 'tidak ada', { status: 404 }),
  dropRouter('xr_gone', 'dengan pelanggan'),
]);

// ── What the routers heard ──
const sorted = (side) => heard[side].map((c) => JSON.stringify(c)).sort();
check('perintah router', sorted('legacy'), sorted('rust'));
const commands = sorted('legacy').join('\n');
for (const text of ['/ppp/active/set =.id=*1 =rate-limit=50M/25M', '/queue/simple/set =.id=*Q1 =max-limit=50M/25M'])
  if (!commands.includes(text)) weak(`legacy did not send ${text}`);
if (heard.both.length < 4) weak(`only ${heard.both.length} login checks`);
const radclient = (side) => {
  try { return readFileSync(`${process.env.RADCLIENT_LOGS}/${side}`, 'utf8').split('--end--\n').filter(Boolean).sort(); } catch { return []; }
};
check('paket CoA', radclient('legacy'), radclient('rust'));
if (!radclient('legacy').some((p) => p.includes('disconnect') && p.includes('u-xr_drop'))) weak('legacy did not fall back to a disconnect');

await tamper(`UPDATE nas SET port = ${PORTS.legacy} WHERE id = 'xr_run'`);
const tables = ['pppoe_profiles', 'nas', 'radgroupreply', 'radgroupcheck', 'pppoe_users', 'external_task', 'activity_logs'];
await compareTables(tables, { unordered: tables });
await finish();
