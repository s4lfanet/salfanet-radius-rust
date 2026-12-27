// The pppoe_session_sync job on both backends, each on its own copy of the database, with stand-ins for two routers.
// Compared: the answers and the radacct rows. No real MikroTik is involved.
import { randomBytes } from 'node:crypto';
import { DONE, router, row } from './standin-router.mjs';
import { compareTables, finish, scenario, seed, tamper } from './write-diff.mjs';

const heard = { legacy: [], rust: [] };
const PPP = {
  one: [
    { '.id': '*1', name: 'u-sy_on', address: '10.5.0.1', 'caller-id': 'AA:01', uptime: '1h' },
    { '.id': '*2', name: 'u-sy_new', address: '10.5.0.2', 'caller-id': 'AA:02', uptime: '2d3h' },
    { '.id': '*3', name: 'u-sy_mirror', address: '10.5.0.3', 'caller-id': 'AA:03', uptime: '5m' },
    { '.id': '*4', name: 'u-sy_homeless', uptime: '5m' },
    { '.id': '*5', name: 'sy-stranger', uptime: '5m' },
  ],
  two: [],
};
const IFACES = { one: [{ name: '<pppoe-u-sy_new>', type: 'pppoe-in', 'rx-byte': '1000', 'tx-byte': '2000' }, { name: 'pppoe-u-sy_mirror', type: 'pppoe-in', 'rx-byte': '30', 'tx-byte': '40' }], two: [] };
const answer = (name) => (command) => {
  if (command === '/ppp/active/print') return [...PPP[name].map(row), DONE];
  if (command === '/interface/print') return [...IFACES[name].map(row), DONE];
  return [DONE];
};
const PORTS = { legacy: { one: 28771, two: 28772 }, rust: { one: 28781, two: 28782 } };
for (const [side, ports] of Object.entries(PORTS)) for (const [name, port] of Object.entries(ports)) await router(heard, side, name, port, answer(name));

const secret = () => randomBytes(9).toString('hex');
const login = secret();
const shared = secret();
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const old = sql(Date.now() - 200 * 86_400_000);

// The legacy database outlives this script: keep what it changes and put it back.
await seed('CREATE TABLE sy_keep_nas AS SELECT id, isActive, updatedAt FROM nas');
await seed('CREATE TABLE sy_keep_radacct AS SELECT * FROM radacct');
await seed('DELETE FROM radacct');
await seed('ALTER TABLE radacct AUTO_INCREMENT = 9300000');
await seed('UPDATE nas SET isActive = 0');
const nas = (name, n) => seed(`INSERT INTO nas (id, name, nasname, shortname, ipAddress, username, password, port, secret, authMode, isActive, createdAt, updatedAt)
  VALUES ('sy_${name}', 'Router ${name}', '192.0.2.${n}', 'sy_${name}', '127.0.0.1', 'admin', '${login}', ${PORTS.legacy[name]}, '${shared}', 'radius', 1, '${old}', '${old}')`);
await nas('one', 241);
await nas('two', 242);
for (const name of ['one', 'two']) await tamper(`UPDATE nas SET port = ${PORTS.rust[name]} WHERE port = ${PORTS.legacy[name]}`);

const customer = (id, routerId) => seed(`INSERT INTO pppoe_users (id, username, password, name, phone, status, routerId, subscriptionType, postpaidIsolirMode, connectionType, createdAt, updatedAt)
  VALUES ('${id}', 'u-${id}', '${secret()}', 'Pelanggan ${id}', '', 'active', ${routerId ? `'${routerId}'` : 'NULL'}, 'PREPAID', 'DUE_DATE', 'PPPOE', '${old}', '${old}')`);
for (const id of ['sy_on', 'sy_gone', 'sy_far', 'sy_new', 'sy_mirror']) await customer(id, 'sy_one');
await customer('sy_homeless', null);
await seed(`INSERT INTO hotspot_profiles (id, name, costPrice, sellingPrice, speed, validityUnit, validityValue, createdAt, updatedAt)
  VALUES ('sy_hs', 'Voucher SY', 1000, 2000, '5M/5M', 'DAYS', 1, '${old}', '${old}')`);
await seed(`INSERT INTO hotspot_vouchers (id, code, profileId, status, createdAt, updatedAt) VALUES ('v_sy', 'SYVOUCHER', 'sy_hs', 'ACTIVE', '${old}', '${old}')`);

const acct = (session, user, nasIp) => seed(`INSERT INTO radacct (acctsessionid, acctuniqueid, username, nasipaddress, acctstarttime, calledstationid, callingstationid, acctterminatecause, framedipaddress)
  VALUES ('${session}', 'sy-uniq-${session}', '${user}', '${nasIp}', '${sql(Date.now() - 3_600_000)}', '', '', '', '')`);
await acct('y-on', 'u-sy_on', '192.0.2.241');
await acct('y-gone', 'u-sy_gone', '192.0.2.241');        // not on its router any more
await acct('y-far', 'u-sy_far', '198.51.100.8');         // a router nobody asked
await acct('y-unknown', 'sy-nobody', '192.0.2.242');     // no such account
await acct('y-voucher', 'SYVOUCHER', '192.0.2.241');     // left to the hotspot job
await acct('mt-sync-old', 'u-sy_mirror', '192.0.2.241'); // added by an earlier run: refreshed

const secretHeader = { 'x-cron-secret': 'compat-ci' };
const post = (note, expect) => ({ method: 'POST', path: '/api/cron', headers: secretHeader, body: { type: 'pppoe_session_sync' }, note, expect });
// Session ids of added rows hold the time of the run.
const settle = () => seed(`UPDATE radacct SET acctsessionid = CONCAT('mt-sync-X-', username), acctuniqueid = CONCAT('mt-X-', username)
  WHERE acctsessionid LIKE 'mt-sync-%' AND acctsessionid <> 'mt-sync-old'`);

await scenario('first run', [post('closes, adds and refreshes', { status: 200, 'result.total': 6, 'result.closed': 1, 'result.orphaned': 1, 'result.synced': 4, 'result.created': 1 })]);
await settle();
await compareTables(['radacct']);
await scenario('second run', [post('nothing left to do', { status: 200, 'result.closed': 0, 'result.created': 0 })]);
await compareTables(['radacct']);
await seed('UPDATE radacct SET acctstoptime = acctstarttime WHERE acctstoptime IS NULL');
await scenario('nothing open', [post('nothing is added either', { status: 200, 'result.total': 0, 'result.created': 0 })]);
await compareTables(['radacct']);

await seed('DELETE FROM radacct');
await seed('INSERT INTO radacct SELECT * FROM sy_keep_radacct');
await seed(`DELETE FROM hotspot_vouchers WHERE id = 'v_sy'`);
await seed(`DELETE FROM hotspot_profiles WHERE id = 'sy_hs'`);
await seed(`DELETE FROM pppoe_users WHERE id LIKE 'sy\\_%'`);
await seed(`DELETE FROM nas WHERE id IN ('sy_one', 'sy_two')`);
await seed('UPDATE nas n JOIN sy_keep_nas k ON k.id = n.id SET n.isActive = k.isActive, n.updatedAt = k.updatedAt');
await seed('DROP TABLE sy_keep_nas');
await seed('DROP TABLE sy_keep_radacct');
await finish();
