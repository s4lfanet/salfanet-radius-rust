// The hotspot_sync job and POST /api/sessions/sync on both backends, each on its own copy of the database, with a
// stand-in for one router and a second router that does not answer. Compared: the answers and the rows. No real
// MikroTik is involved.
import { randomBytes } from 'node:crypto';
import { DONE, router, row } from './standin-router.mjs';
import { compareTables, compareTimes, finish, scenario, seed, tamper } from './write-diff.mjs';

const heard = { legacy: [], rust: [] };
const ROWS = {
  '/ip/hotspot/active/print': [
    { '.id': '*1', user: 'HSNEW', address: '10.9.0.1', 'mac-address': 'AA:01', uptime: '2h', 'bytes-in': '100', 'bytes-out': '200' },
    { '.id': '*2', user: 'HSADD', address: '10.9.0.2', 'mac-address': 'AA:02', uptime: '1d3h', 'bytes-in': '300', 'bytes-out': '400' },
    { '.id': '*3', user: 'HSKEEP', address: '10.9.0.3', 'mac-address': 'AA:03', uptime: '5m', 'bytes-in': '1', 'bytes-out': '2' },
    { '.id': '*4', user: 'sy-stranger', uptime: '5m' },
  ],
  '/ip/hotspot/user/print': ['HSNEW', 'HSADD', 'HSKEEP', 'HSGHOST', 'HSREAL', 'HSOVER', 'HSRAD'].map((name, i) => ({ '.id': `*u${i}`, name })),
  '/system/scheduler/print': [],
  '/system/script/print': [],
};
const answer = (command) => [...(ROWS[command] ?? []).map(row), DONE];
const PORTS = { legacy: 28773, rust: 28783 };
for (const [side, port] of Object.entries(PORTS)) await router(heard, side, 'one', port, answer);

const secret = () => randomBytes(9).toString('hex');
const login = secret();
const shared = secret();
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const HOUR = 3_600_000;
const old = sql(Date.now() - 200 * 24 * HOUR);

// The legacy database outlives this script: keep what it changes and put it back.
await seed('CREATE TABLE hy_keep_nas AS SELECT id, isActive, updatedAt FROM nas');
await seed('CREATE TABLE hy_keep_radacct AS SELECT * FROM radacct');
await seed('CREATE TABLE hy_keep_vouchers AS SELECT id, status, firstLoginAt, expiresAt, updatedAt FROM hotspot_vouchers');
await seed('CREATE TABLE hy_keep_reply AS SELECT * FROM radgroupreply');
await seed('DELETE FROM radacct');
await seed('ALTER TABLE radacct AUTO_INCREMENT = 9400000');
await seed('UPDATE nas SET isActive = 0');
const nas = (name, n, port) => seed(`INSERT INTO nas (id, name, nasname, shortname, ipAddress, username, password, port, secret, authMode, isActive, createdAt, updatedAt)
  VALUES ('hy_${name}', 'Router HY ${name}', '192.0.2.${n}', 'hy_${name}', '127.0.0.1', 'admin', '${login}', ${port}, '${shared}', 'radius', 1, '${old}', '${old}')`);
await nas('one', 231, PORTS.legacy);
await nas('two', 232, 1); // nothing listens there
await tamper(`UPDATE nas SET port = ${PORTS.rust} WHERE port = ${PORTS.legacy}`);

await seed(`INSERT INTO hotspot_profiles (id, name, costPrice, sellingPrice, speed, validityUnit, validityValue, createdAt, updatedAt)
  VALUES ('hy_hs', 'Voucher HY 2 (5M)', 1000, 2000, '5M/5M', 'DAYS', 2, '${old}', '${old}')`);
// The time left is compared in thousands of seconds, so it starts well inside one.
const later = sql(Date.now() + 100_200_000);
const before = sql(Date.now() - HOUR);
const voucher = (code, status, first, expires, routerId = 'hy_one') => seed(`INSERT INTO hotspot_vouchers (id, code, profileId, routerId, status, firstLoginAt, expiresAt, createdAt, updatedAt)
  VALUES ('v_${code}', '${code}', 'hy_hs', '${routerId}', '${status}', ${first ? `'${first}'` : 'NULL'}, ${expires ? `'${expires}'` : 'NULL'}, '${old}', '${old}')`);
await voucher('HSNEW', 'WAITING', null, null);            // connected: activated, row added
await voucher('HSADD', 'ACTIVE', before, later);          // connected without a row: added
await voucher('HSKEEP', 'ACTIVE', before, later);         // connected, row of its own: kept
await voucher('HSGHOST', 'ACTIVE', before, later);        // not connected, row of this job: closed
await voucher('HSREAL', 'ACTIVE', before, later);         // not connected, row of RADIUS: left
await voucher('HSOVER', 'ACTIVE', before, before);        // time up: expired, row closed
await voucher('HSRAD', 'WAITING', null, null, 'hy_two');  // open RADIUS session: activated
await voucher('HSIDLE', 'WAITING', null, before, 'hy_two'); // time up before use
const acct = (session, user) => seed(`INSERT INTO radacct (acctsessionid, acctuniqueid, username, nasipaddress, acctstarttime, calledstationid, callingstationid, acctterminatecause, framedipaddress)
  VALUES ('${session}', 'hy-uniq-${session}', '${user}', '192.0.2.231', '${before}', '', '', '', '')`);
await acct('hs-sync-keep', 'HSKEEP');
await acct('hs-sync-ghost', 'HSGHOST');
await acct('y-real', 'HSREAL');
await acct('y-over', 'HSOVER');
await acct('y-rad', 'HSRAD');
for (const code of ['HSNEW', 'HSADD', 'HSKEEP', 'HSOVER']) {
  await seed(`INSERT INTO radgroupreply (groupname, attribute, op, value) VALUES ('hotspot-voucherhy25m-${code}', 'Session-Timeout', ':=', '172800')`);
}

// Added rows hold the time of the run; the time left differs by the seconds between the two sides.
const settle = async () => {
  await seed(`UPDATE radacct SET acctsessionid = CONCAT('hs-sync-X-', username), acctuniqueid = CONCAT('hs-X-', username)
    WHERE acctsessionid LIKE 'hs-sync-%' AND acctsessionid NOT IN ('hs-sync-keep', 'hs-sync-ghost')`);
  await seed(`UPDATE radgroupreply SET value = ROUND(value, -3) WHERE attribute = 'Session-Timeout' AND groupname LIKE 'hotspot-%' AND value + 0 > 1000`);
};
const compare = async () => {
  await settle();
  await compareTables(['radacct', 'radgroupreply', 'hotspot_vouchers']);
  await compareTimes('hotspot_vouchers', 'id', ['firstLoginAt', 'expiresAt']);
};

const post = (note, expect) => ({ method: 'POST', path: '/api/cron', headers: { 'x-cron-secret': 'compat-ci' }, body: { type: 'hotspot_sync' }, note, ignore: ['errors'], expect });
await scenario('first run', [post('activates, expires, closes and adds', { status: 200, 'result.syntheticCreated': 2, 'result.syntheticClosed': 1 })]);
await compare();
const sync = (type, actor, note, expect, more = {}) => ({ method: 'POST', path: `/api/sessions/sync${type ? `?type=${type}` : ''}`, actor, note, ignore: ['errors'], expect, ...more });
await scenario('the route', [
  sync('hotspot', null, 'nobody', { status: 401 }, { statusOnly: true }),
  sync('hotspot', 'viewer', 'no permission', { status: 403 }, { statusOnly: true }),
  sync('hotspot', 'super', 'the hotspot job alone', { status: 200, 'result.hotspot.syntheticCreated': 0 }),
  sync('', 'super', 'both jobs', { status: 200, 'result.hotspot.syntheticClosed': 0 }),
  sync('other', 'super', 'an unknown type runs the PPPoE job', { status: 200 }),
]);
await compare();

await seed('DELETE FROM radacct');
await seed('INSERT INTO radacct SELECT * FROM hy_keep_radacct');
await seed(`DELETE FROM hotspot_vouchers WHERE profileId = 'hy_hs'`);
await seed(`DELETE FROM hotspot_profiles WHERE id = 'hy_hs'`);
await seed('UPDATE hotspot_vouchers v JOIN hy_keep_vouchers k ON k.id = v.id SET v.status = k.status, v.firstLoginAt = k.firstLoginAt, v.expiresAt = k.expiresAt, v.updatedAt = k.updatedAt');
await seed('DELETE FROM radgroupreply');
await seed('INSERT INTO radgroupreply SELECT * FROM hy_keep_reply');
await seed(`DELETE FROM nas WHERE id IN ('hy_one', 'hy_two')`);
await seed('UPDATE nas n JOIN hy_keep_nas k ON k.id = n.id SET n.isActive = k.isActive, n.updatedAt = k.updatedAt');
for (const table of ['nas', 'radacct', 'vouchers', 'reply']) await seed(`DROP TABLE hy_keep_${table}`);
await finish();
