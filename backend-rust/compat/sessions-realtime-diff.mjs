// GET /api/sessions/realtime on both backends with stand-in routers. The legacy route lists routers as they answer,
// so sessions are compared sorted by ID; the start time is compared as "now less the uptime".
import { randomBytes } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { DONE, router, row } from './standin-router.mjs';
import { check, finish, seed, tamper, weak } from './write-diff.mjs';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const heard = { legacy: [], rust: [] };
const PPP = {
  one: [
    { '.id': '*1', name: 'u-rt_cust', address: '10.9.0.1', 'caller-id': 'AA:00:00:00:00:01', uptime: '1w2d3h4m5s', 'session-id': '0x81A0' },
    { '.id': '*2', name: 'rt-unknown', 'local-address': '10.9.0.254', uptime: '45s' },
  ],
  two: [{ '.id': '*1', name: 'rt-second', address: '10.9.1.1', uptime: '2h15m' }],
};
const IFACES = {
  one: [{ name: '<pppoe-u-rt_cust>', type: 'pppoe-in', 'rx-byte': '1152', 'tx-byte': '5368709120' }, { name: 'ether1', type: 'ether', 'rx-byte': '999', 'tx-byte': '999' }],
  two: [],
};
const HOTSPOT = {
  one: [
    { '.id': '*H1', user: 'RTCODE', address: '10.8.0.1', 'mac-address': 'BB:00:00:00:00:01', uptime: '10m', 'bytes-in': '100', 'bytes-out': '2000000', server: 'hs1' },
    { '.id': '*H2', user: 'rt-walkin', address: '10.8.0.2', 'mac-address': 'BB:00:00:00:00:02', uptime: '5s', 'session-id': '7' },
  ],
  two: [],
};
const answer = (name) => (command) => {
  const list = (rows) => [...rows.map(row), DONE];
  if (command === '/ppp/active/print') return list(PPP[name]);
  if (command === '/interface/print') return list(IFACES[name]);
  if (command === '/ip/hotspot/active/print') return list(HOTSPOT[name]);
  return [DONE];
};
const PORTS = { legacy: { one: 28751, two: 28752 }, rust: { one: 28761, two: 28762 } };
for (const [side, ports] of Object.entries(PORTS)) for (const [name, port] of Object.entries(ports)) await router(heard, side, name, port, answer(name));

const login = randomBytes(9).toString('hex');
const old = '2025-01-01 00:00:00';
await seed('CREATE TABLE rt_keep_nas AS SELECT id, isActive, updatedAt FROM nas');
await seed('UPDATE nas SET isActive = 0');
for (const [n, name] of [[231, 'one'], [232, 'two']]) {
  await seed(`INSERT INTO nas (id, name, nasname, shortname, ipAddress, username, password, port, secret, authMode, isActive, createdAt, updatedAt)
    VALUES ('rt_${name}', 'Router RT ${name}', '192.0.2.${n}', 'rt_${name}', '127.0.0.1', 'admin', '${login}', ${PORTS.legacy[name]}, 'x', 'radius', 1, '${old}', '${old}')`);
  await tamper(`UPDATE nas SET port = ${PORTS.rust[name]} WHERE id = 'rt_${name}'`);
}
await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('rt_plan', 'Paket RT', 100000, '${old}', '${old}', 10, 10, 'grp_rt', 'MONTHS', 1)`);
await seed(`INSERT INTO pppoe_users (id, username, password, name, phone, status, profileId, subscriptionType, postpaidIsolirMode, connectionType, createdAt, updatedAt)
  VALUES ('rt_cust', 'u-rt_cust', 'x', 'Pelanggan RT', '620009', 'active', 'rt_plan', 'PREPAID', 'DUE_DATE', 'PPPOE', '${old}', '${old}')`);
await seed(`INSERT INTO hotspot_profiles (id, name, costPrice, sellingPrice, speed, validityUnit, validityValue, createdAt, updatedAt)
  VALUES ('rt_hs', 'Voucher RT', 1000, 2000, '5M/5M', 'DAYS', 1, '${old}', '${old}')`);
await seed(`INSERT INTO hotspot_vouchers (id, code, profileId, status, batchCode, createdAt, updatedAt) VALUES ('rt_voucher', 'RTCODE', 'rt_hs', 'ACTIVE', 'RT-1', '${old}', '${old}')`);

const get = async (base, query, actor) => {
  const token = actor ? fixtures.tokens.admin[actor] : null;
  const response = await fetch(`${base}/api/sessions/realtime?${query}`, { headers: token ? { cookie: `next-auth.session-token=${token}` } : {} });
  if (!response.ok) return { status: response.status };
  const body = await response.json();
  body.sessions?.sort((a, b) => a.id.localeCompare(b.id));
  for (const session of body.sessions ?? []) {
    session.startTime = Math.abs(Date.now() - Date.parse(session.startTime) - session.duration * 1000) < 60_000;
  }
  return { status: response.status, body };
};
for (const [label, query, actor, rows] of [
  ['everything', '', 'super', 5],
  ['pppoe', 'type=pppoe', 'super', 3],
  ['hotspot', 'type=hotspot', 'super', 2],
  ['an unknown type', 'type=nope', 'super', 0],
  ['one router', 'routerId=rt_two', 'super', 1],
  ['no such router', 'routerId=rt_nowhere', 'super', 0],
  ['search by address', 'search=10.9.0.254', 'super', 1],
  ['search by MAC', 'search=bb:00', 'super', 2],
  ['signed out', '', null],
  ['viewer', '', 'viewer'],
]) {
  const [legacy, rust] = [await get('http://127.0.0.1:3101', query, actor), await get('http://127.0.0.1:3102', query, actor)];
  check(label, legacy, rust);
  if (rows !== undefined && legacy.body?.sessions?.length !== rows) weak(`${label}: legacy answered ${legacy.body?.sessions?.length} sessions, not ${rows}`);
}

await seed(`DELETE FROM hotspot_vouchers WHERE id = 'rt_voucher'`);
await seed(`DELETE FROM hotspot_profiles WHERE id = 'rt_hs'`);
await seed(`DELETE FROM pppoe_users WHERE id = 'rt_cust'`);
await seed(`DELETE FROM pppoe_profiles WHERE id = 'rt_plan'`);
await seed(`DELETE FROM nas WHERE id LIKE 'rt\\_%'`);
await seed('UPDATE nas n JOIN rt_keep_nas k ON k.id = n.id SET n.isActive = k.isActive, n.updatedAt = k.updatedAt');
await seed('DROP TABLE rt_keep_nas');
await finish();
process.exit(process.exitCode ?? 0);
