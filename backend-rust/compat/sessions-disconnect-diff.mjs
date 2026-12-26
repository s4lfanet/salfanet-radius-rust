// POST /api/sessions/disconnect on both backends, each on its own copy of the database, with stand-ins for two routers
// and for `radclient`. Compared: the answers, the RouterOS API commands, the packets, and the radacct and activity_logs
// rows. No real MikroTik or FreeRADIUS is involved.
import { randomBytes } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { DONE, router, row } from './standin-router.mjs';
import { check, compareTables, finish, scenario, seed, tamper, weak } from './write-diff.mjs';

const heard = { legacy: [], rust: [] };
const PPP = { one: [{ '.id': '*1', name: 'u-sx_p1' }, { '.id': '*2', name: 'u-sx_p1' }], two: [{ '.id': '*3', name: 'u-sx_p2' }, { '.id': '*4', name: 'u-sx_far' }] };
const HOTSPOT = {
  one: [{ '.id': '*H2', username: 'sx_h2' }, { '.id': '*H3', user: 'sx_stuck' }],
  two: [{ '.id': '*H1', user: 'sx_h1' }],
};
const answer = (name) => (command, rest) => {
  const filter = rest.find((w) => w.startsWith('?'))?.slice(1).split('=');
  const list = (rows) => [...rows.filter((r) => !filter || r[filter[0]] === filter.slice(1).join('=')).map(row), DONE];
  if (command === '/ppp/active/print') return list(PPP[name]);
  if (command === '/ip/hotspot/active/print') return list(HOTSPOT[name]);
  if (command === '/ip/hotspot/active/remove' && rest.includes('=.id=*H3')) return [['!trap', '=message=no such item'], DONE];
  return [DONE];
};
const PORTS = { legacy: { one: 28751, two: 28752 }, rust: { one: 28761, two: 28762 } };
for (const [side, ports] of Object.entries(PORTS)) for (const [name, port] of Object.entries(ports)) await router(heard, side, name, port, answer(name));

const secret = () => randomBytes(9).toString('hex');
const login = secret();
const shared = secret();
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const old = sql(Date.now() - 200 * 86_400_000);

await seed('CREATE TABLE sx_keep_nas AS SELECT id, isActive, updatedAt FROM nas');
await seed('CREATE TABLE sx_keep_radacct AS SELECT * FROM radacct');
await seed('DELETE FROM radacct');
await seed('UPDATE nas SET isActive = 0');
const nas = (name, n) => seed(`INSERT INTO nas (id, name, nasname, shortname, ipAddress, username, password, port, secret, authMode, isActive, createdAt, updatedAt)
  VALUES ('sx_${name}', 'Router ${name}', '192.0.2.${n}', 'sx_${name}', '127.0.0.1', 'admin', '${login}', ${PORTS.legacy[name]}, '${shared}', 'radius', 1, '${old}', '${old}')`);
await nas('one', 231);
await nas('two', 232);
for (const name of ['one', 'two']) await tamper(`UPDATE nas SET port = ${PORTS.rust[name]} WHERE port = ${PORTS.legacy[name]}`);

for (const id of ['sx_p1', 'sx_p2', 'sx_lost', 'sx_off', 'sx_far']) {
  await seed(`INSERT INTO pppoe_users (id, username, password, name, phone, status, subscriptionType, postpaidIsolirMode, connectionType, createdAt, updatedAt)
    VALUES ('${id}', 'u-${id}', '${secret()}', 'Pelanggan ${id}', '', 'active', 'PREPAID', 'DUE_DATE', 'PPPOE', '${old}', '${old}')`);
}
let id = 9_100_000;
const acct = (session, user, nasIp, ip = '') => {
  id += 1;
  return seed(`INSERT INTO radacct (radacctid, acctsessionid, acctuniqueid, username, nasipaddress, acctstarttime, calledstationid, callingstationid, acctterminatecause, framedipaddress)
    VALUES (${id}, '${session}', 'sx-uniq-${id}', '${user}', '${nasIp}', '${sql(Date.now() - 3_600_000)}', '', '', '', '${ip}')`);
};
await acct('s-p1', 'u-sx_p1', '192.0.2.231', '10.6.0.1');
await acct('s-lost', 'u-sx_lost', '192.0.2.231', '10.6.0.2');   // not on the router: the packet
await acct('s-h1', 'sx_h1', '192.0.2.232');
await acct('s-h2', 'sx_h2', '192.0.2.231');                     // listed under another field
await acct('s-stuck', 'sx_stuck', '192.0.2.231');               // the router refuses to remove it
await acct('s-gone', 'sx_gone', '192.0.2.232');
await acct('s-far', 'u-sx_far', '198.51.100.7');                // no router has this address: all are asked
await acct('n-p2', 'u-sx_p2', '192.0.2.232');
await acct('n-lost', 'u-sx_lost', '192.0.2.232', '10.6.0.9');

const post = (body, note, o = {}) => ({ method: 'POST', path: '/api/sessions/disconnect', actor: 'super', body, note, expect: { status: 200, success: true }, ...o });
await scenario('refused', [
  post({ usernames: ['u-sx_p1'] }, 'no login', { actor: null, expect: { status: 401 } }),
  post({ usernames: ['u-sx_p1'] }, 'no permission', { actor: 'viewer', expect: { status: 403 } }),
  post({}, 'nothing named', { expect: { status: 400 } }),
  post({ usernames: [] , sessionIds: null }, 'an empty list is something'),
]);
await scenario('by session', [
  post({ sessionIds: ['s-p1', 's-lost', 's-h1', 's-h2', 's-stuck', 's-gone', 's-far', 's-none'] }, 'eight sessions',
    { expect: { status: 200, 'summary.successful': 5, 'summary.failed': 3 } }),
]);
await scenario('by name', [
  post({ usernames: ['u-sx_p2', 'u-sx_lost', 'u-sx_off', 'sx_h1', 'sx_nobody'] }, 'five names',
    { expect: { status: 200, 'summary.successful': 3, 'summary.failed': 2 } }),
]);
await compareTables(['radacct', 'activity_logs']);

const commands = (side) => heard[side].map((c) => JSON.stringify(c)).sort();
check('router commands', commands('legacy'), commands('rust'));
if (!commands('legacy').some((c) => c.includes('/ppp/active/remove'))) weak('the stand-in routers were never asked to remove');
// Destination and attributes; the other options of the program are each backend's own.
const packets = (side) => readFileSync(`${process.env.RADCLIENT_LOGS}/${side}`, 'utf8').split('--end--\n').filter(Boolean)
  .map((p) => { const [args, ...lines] = p.trim().split('\n'); return [args.match(/\S+:\d+ \w+ \S+/)?.[0], ...lines.filter(Boolean).sort()]; })
  .map((p) => JSON.stringify(p)).sort();
check('packets', packets('legacy'), packets('rust'));

await seed('UPDATE nas SET isActive = 0');
await scenario('no router', [post({ usernames: ['u-sx_p1'] }, 'none active', { expect: { status: 400 } })]);

await seed('DELETE FROM radacct');
await seed('INSERT INTO radacct SELECT * FROM sx_keep_radacct');
await seed(`DELETE FROM pppoe_users WHERE id LIKE 'sx\\_%'`);
await seed(`DELETE FROM nas WHERE id IN ('sx_one', 'sx_two')`);
await seed('UPDATE nas n JOIN sx_keep_nas k ON k.id = n.id SET n.isActive = k.isActive, n.updatedAt = k.updatedAt');
await seed('DROP TABLE sx_keep_nas');
await seed('DROP TABLE sx_keep_radacct');
await finish();
