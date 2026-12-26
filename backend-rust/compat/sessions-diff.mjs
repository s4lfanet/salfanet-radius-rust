// GET /api/sessions on both backends, each on its own copy of the database, with stand-ins for two routers. Compared:
// the whole answer and the radacct rows (the route closes sessions that stopped reporting). No real MikroTik is
// involved, so this shows that Rust reads the same replies the same way, not what a real router sends.
import { randomBytes } from 'node:crypto';
import { DONE, router, row } from './standin-router.mjs';
import { compareTables, finish, scenario, seed, tamper } from './write-diff.mjs';

const heard = { legacy: [], rust: [] };
const IFACES = {
  local: [
    { name: '<pppoe-u-sl_ppp>', type: 'pppoe-in', 'rx-byte': '1152', 'tx-byte': '5368709120' },
    { name: 'pppoe-u-sl_live', type: 'pppoe-in', 'rx-byte': '2048', 'tx-byte': '4096' },
    { name: 'ether1', type: 'ether', 'rx-byte': '999', 'tx-byte': '999' },
  ],
  radius: [],
};
const PPP = {
  local: [
    { '.id': '*1', name: 'u-sl_ppp', address: '10.9.0.1', 'caller-id': 'AA:00:00:00:00:01', uptime: '1d2h3m4s' },
    { '.id': '*2', name: 'u-sl_live', address: '10.9.0.2', 'caller-id': 'AA:00:00:00:00:02', uptime: '2h15m' },
    { '.id': '*3', name: 'sl-unknown', address: '10.9.0.3', uptime: '30s' },
    { '.id': '*4', name: 'u-sl_blank', address: '10.9.0.4', 'caller-id': 'AA:00:00:00:00:04', uptime: '1w' },
  ],
  radius: [{ '.id': '*1', name: 'sl-hidden', address: '10.9.1.1', uptime: '5m' }, { '.id': '*2', name: 'u-sl_rad', address: '10.9.1.2', uptime: '5m' }],
};
const HOTSPOT = {
  local: [
    { '.id': '*H1', user: 'SLORPHAN', address: '10.8.0.1', 'mac-address': 'BB:00:00:00:00:01', uptime: '10m', 'bytes-in': '100', 'bytes-out': '2000000' },
    { '.id': '*H2', user: 'SLACCT', address: '10.8.0.2', 'mac-address': 'BB:00:00:00:00:02', uptime: '20m', 'bytes-in': '300', 'bytes-out': '400' },
    { '.id': '*H3', user: 'sl-walkin', address: '10.8.0.3', 'mac-address': 'BB:00:00:00:00:03', uptime: '1m', 'bytes-in': '1', 'bytes-out': '2' },
  ],
  radius: [],
};
const answer = (name) => (command) => {
  const list = (rows) => [...rows.map(row), DONE];
  if (command === '/ppp/active/print') return list(PPP[name]);
  if (command === '/interface/print') return list(IFACES[name]);
  if (command === '/ip/hotspot/active/print') return list(HOTSPOT[name]);
  return [DONE];
};
const PORTS = { legacy: { local: 28731, radius: 28732 }, rust: { local: 28741, radius: 28742 } };
for (const [side, ports] of Object.entries(PORTS)) for (const [name, port] of Object.entries(ports)) await router(heard, side, name, port, answer(name));

const secret = () => randomBytes(9).toString('hex');
const login = secret();
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const HOUR = 3_600_000;
const now = Date.now();
const old = sql(now - 200 * 24 * HOUR);

// The legacy database outlives this script: keep what it changes and put it back.
await seed('CREATE TABLE sl_keep_nas AS SELECT id, isActive, updatedAt FROM nas');
await seed('CREATE TABLE sl_keep_radacct AS SELECT * FROM radacct');
await seed('DELETE FROM radacct');
await seed('UPDATE nas SET isActive = 0');

const nas = (id, n, name, mode) => seed(`INSERT INTO nas (id, name, nasname, shortname, ipAddress, username, password, port, secret, authMode, isActive, createdAt, updatedAt)
  VALUES ('${id}', 'Router ${id}', '192.0.2.${n}', '${id}', '127.0.0.1', 'admin', '${login}', ${PORTS.legacy[name]}, '${secret()}', '${mode}', 1, '${old}', '${old}')`);
await nas('sl_local', 221, 'local', 'local');
await nas('sl_radius', 222, 'radius', 'radius');
for (const name of ['local', 'radius']) await tamper(`UPDATE nas SET port = ${PORTS.rust[name]} WHERE port = ${PORTS.legacy[name]}`);

await seed(`INSERT INTO pppoe_areas (id, name, isActive, createdAt, updatedAt) VALUES ('sl_area', 'Area SL', 1, '${old}', '${old}')`);
await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('sl_plan', 'Paket SL', 100000, '${old}', '${old}', 10, 10, 'grp_sl', 'MONTHS', 1)`);
const customer = (id, phone, area) => seed(`INSERT INTO pppoe_users (id, username, password, name, phone, status, profileId, areaId, subscriptionType, postpaidIsolirMode, connectionType, createdAt, updatedAt)
  VALUES ('${id}', 'u-${id}', '${secret()}', 'Pelanggan ${id}', '${phone}', 'active', 'sl_plan', ${area ? `'sl_area'` : 'NULL'}, 'PREPAID', 'DUE_DATE', 'PPPOE', '${old}', '${old}')`);
for (const [id, phone, area] of [['sl_ppp', '620001', true], ['sl_live', '620002', false], ['sl_blank', '620003', true], ['sl_rad', '620004', true], ['sl_idle', '620005', true], ['sl_stale', '620006', true]]) await customer(id, phone, area);

await seed(`INSERT INTO agents (id, name, phone, createdAt, updatedAt) VALUES ('sl_agent', 'Agen SL', '6281100', '${old}', '${old}')`);
await seed(`INSERT INTO hotspot_profiles (id, name, costPrice, sellingPrice, speed, validityUnit, validityValue, createdAt, updatedAt)
  VALUES ('sl_hs', 'Voucher SL', 1000, 2000, '5M/5M', 'DAYS', 1, '${old}', '${old}')`);
const voucher = (code, o = {}) => seed(`INSERT INTO hotspot_vouchers (id, code, profileId, routerId, agentId, status, batchCode, firstLoginAt, expiresAt, createdAt, updatedAt)
  VALUES ('v_${code}', '${code}', 'sl_hs', ${o.router === null ? 'NULL' : `'sl_local'`}, ${o.agent ? `'sl_agent'` : 'NULL'}, 'ACTIVE', 'SL-1', '${sql(now - (o.since ?? 3) * HOUR)}', ${o.expires ? `'${sql(now + 48 * HOUR)}'` : 'NULL'}, '${old}', '${old}')`);
await voucher('SLORPHAN', { agent: true, expires: true });   // online on the router, only an old stopped row
await voucher('SLOFF');                                      // ACTIVE but nowhere online: hidden
await voucher('SLENDED');                                    // stopped after this login
await voucher('SLACCT', { router: null });                   // has an open accounting row without MAC
await voucher('SLDRY');                                      // open row, not on any router

let id = 9_000_000;
const acct = (user, nasIp, o = {}) => {
  id += 1;
  const start = sql(now - (o.started ?? 2) * HOUR);
  const update = o.update === null ? 'NULL' : `'${sql(now - (o.update ?? 0.1) * HOUR)}'`;
  return seed(`INSERT INTO radacct (radacctid, acctsessionid, acctuniqueid, username, nasipaddress, acctstarttime, acctupdatetime, acctstoptime, acctsessiontime, acctinputoctets, acctoutputoctets, calledstationid, callingstationid, acctterminatecause, framedipaddress)
    VALUES (${id}, 'sl-${id}', 'sl-uniq-${id}', '${user}', '${nasIp}', '${start}', ${update}, ${o.stop ? `'${sql(now - o.stop * HOUR)}'` : 'NULL'}, ${o.seconds ?? 'NULL'}, ${o.in ?? 0}, ${o.out ?? 0}, '${o.called ?? ''}', '${o.mac ?? ''}', '', '${o.ip ?? ''}')`);
};
await acct('u-sl_ppp', '192.0.2.221', { ip: '10.7.0.1', mac: 'CC:00:00:00:00:01', in: 111, out: 222, called: 'pppoe-svc' });
await acct('u-sl_blank', '192.0.2.221', { started: 3 });
await acct('u-sl_rad', '192.0.2.222', { started: 4, ip: '10.7.0.4', in: 1536, out: 3_000_000 });
await acct('u-sl_idle', '198.51.100.9', { started: 5, seconds: 3661 });
await acct('u-sl_stale', '192.0.2.221', { started: 20, update: 12 });
await acct('SLACCT', '192.0.2.221', { started: 1, ip: '10.8.9.2' });
await acct('SLDRY', '192.0.2.221', { started: 1.5 });
await acct('SLDRY', '192.0.2.221', { started: 30, update: 29, stop: 29, mac: 'DD:00:00:00:00:09' });
await acct('SLORPHAN', '192.0.2.221', { started: 40, update: 39, stop: 39, ip: '10.8.7.7' });
await acct('SLENDED', '192.0.2.221', { started: 2, update: 1, stop: 1 });
await acct('sl-ghost', '192.0.2.221', { started: 2.5 });

const get = (query, note) => ({ method: 'GET', path: `/api/sessions${query}`, actor: 'super', note, expect: { status: 200 }, future: ['expiresAt'] });
await scenario('sessions', [
  { method: 'GET', path: '/api/sessions', note: 'no login', expect: { status: 401 } },
  { ...get('', 'everything'), expect: { status: 200, 'stats.pppoe': 6, 'stats.hotspot': 4 } }, // the stand-ins were really asked
  get('?type=pppoe', 'pppoe'),
  get('?type=hotspot', 'hotspot'),
  get('?type=other', 'unknown type'),
  get('?routerId=sl_radius', 'one router'),
  get('?routerId=missing', 'no such router'),
  get('?search=sl_PPP', 'search by username'),
  get('?search=CC%3A00', 'search by MAC'),
  get('?search=620002', 'search by phone, router only'),
  get('?search=%25', 'a percent sign is only itself'),
  get('?limit=3&page=2', 'second page'),
  get('?limit=3&page=99', 'past the end'),
  get('?limit=abc&page=2', 'no number'),
]);
await compareTables(['radacct']);

await seed('DELETE FROM radacct');
await seed('INSERT INTO radacct SELECT * FROM sl_keep_radacct');
await seed(`DELETE FROM hotspot_vouchers WHERE profileId = 'sl_hs'`);
await seed(`DELETE FROM hotspot_profiles WHERE id = 'sl_hs'`);
await seed(`DELETE FROM agents WHERE id = 'sl_agent'`);
await seed(`DELETE FROM pppoe_users WHERE id LIKE 'sl\\_%'`);
await seed(`DELETE FROM pppoe_profiles WHERE id = 'sl_plan'`);
await seed(`DELETE FROM pppoe_areas WHERE id = 'sl_area'`);
await seed(`DELETE FROM nas WHERE id IN ('sl_local', 'sl_radius')`);
await seed('UPDATE nas n JOIN sl_keep_nas k ON k.id = n.id SET n.isActive = k.isActive, n.updatedAt = k.updatedAt');
await seed('DROP TABLE sl_keep_nas');
await seed('DROP TABLE sl_keep_radacct');
await finish();
