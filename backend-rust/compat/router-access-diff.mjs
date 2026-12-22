// Giving access back on the router: POST /api/collector/mark-paid and /promise on both backends, each on its own copy
// of the database, with stand-ins for the routers and for `radclient`. Compared: the RouterOS API commands each
// backend sends, the CoA packets and the radacct rows. No real MikroTik or FreeRADIUS is involved, so this proves
// that Rust asks a router for the same changes, not that a real router accepts them.
import { createServer } from 'node:net';
import { randomBytes } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { SignJWT } from 'jose';
import { check, compareTables, finish, scenario, seed, tamper, weak } from './write-diff.mjs';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const mint = (id) => new SignJWT({ id, role: 'collector', type: 'admin_user' }).setProtectedHeader({ alg: 'HS256' })
  .setIssuedAt().setExpirationTime('1h').sign(new TextEncoder().encode(fixtures.secrets.portal));

// ── RouterOS API: a sentence is a run of length-prefixed words, closed by an empty one ──
const word = (text) => {
  const bytes = Buffer.from(text);
  const n = bytes.length;
  return Buffer.concat([n < 0x80 ? Buffer.from([n]) : Buffer.from([0x80 | (n >> 8), n & 0xff]), bytes]);
};
const sentence = (words) => Buffer.concat([...words.map(word), Buffer.from([0])]);
const row = (attributes) => ['!re', ...Object.entries(attributes).map(([k, v]) => `=${k}=${v}`)];
const DONE = ['!done'];
// One list per connection: what a backend asked for, in order.
const heard = { legacy: [], rust: [] };
const SECRETS = [{ '.id': '*A', name: 'u-ra_ppp', disabled: 'true', profile: 'isolir' }, { '.id': '*B', name: 'u-ra_prom', disabled: 'true' }];
const HOTSPOT = [{ '.id': '*H1', name: 'u-ra_hot' }];
const PPP = [{ '.id': '*1', name: 'u-ra_ppp' }, { '.id': '*2', name: 'u-ra_ppp' }, { '.id': '*3', name: 'u-ra_new' }, { '.id': '*4', name: 'u-ra_radius' }, { '.id': '*5', name: 'u-ra_nort' }, { '.id': '*6', name: 'u-ra_prom' }];
const ACTIVE = [{ '.id': '*9', user: 'u-ra_hot' }];
const answer = (command, rest) => {
  const filter = rest.find((w) => w.startsWith('?'))?.slice(1).split('=');
  const list = (rows) => [...rows.filter((r) => !filter || r[filter[0]] === filter.slice(1).join('=')).map(row), DONE];
  if (command === '/ppp/secret/print') return list(SECRETS);
  if (command === '/ip/hotspot/user/print') return list(HOTSPOT);
  if (command === '/ppp/active/print') return list(PPP);
  if (command === '/ip/hotspot/active/print') return list(ACTIVE);
  return [DONE];
};
const router = (side, name, port, respond) => new Promise((done) => {
  createServer((socket) => {
    let pending = Buffer.alloc(0);
    let words = [];
    const asked = [name];
    heard[side].push(asked);
    socket.on('error', () => {});
    socket.on('data', (chunk) => {
      pending = Buffer.concat([pending, chunk]);
      for (;;) {
        if (!pending.length) return;
        let [size, at] = [pending[0], 1];
        if (size & 0x80) { if (pending.length < 2) return; size = ((size & 0x3f) << 8) | pending[1]; at = 2; }
        if (pending.length < at + size) return;
        const text = pending.subarray(at, at + size).toString();
        pending = pending.subarray(at + size);
        if (size) { words.push(text); continue; }
        if (!words.length) continue;
        const [command, ...all] = words;
        words = [];
        const tag = all.find((w) => w.startsWith('.tag='));
        const rest = all.filter((w) => w !== tag);
        asked.push([command, ...rest].join(' '));
        for (const parts of respond(command, rest)) socket.write(sentence(tag ? [parts[0], tag, ...parts.slice(1)] : parts));
      }
    });
  }).listen(port, '127.0.0.1', done);
});
const refuse = (command) => (command === '/login' ? [['!trap', '=message=invalid user name or password (6)'], DONE] : [DONE]);
const PORTS = { legacy: { local: 28711, radius: 28712, refused: 28713 }, rust: { local: 28721, radius: 28722, refused: 28723 } };
for (const [side, ports] of Object.entries(PORTS)) {
  await router(side, 'local', ports.local, answer);
  await router(side, 'radius', ports.radius, answer);
  await router(side, 'refused', ports.refused, refuse);
}

// Made anew each run: customer and router logins that exist only in the throwaway databases.
const made = new Map();
const credential = (who) => made.get(who) ?? made.set(who, randomBytes(9).toString('hex')).get(who);

const DAY = 86_400_000;
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const old = sql(Date.now() - 200 * DAY);
await seed(`UPDATE nas SET isActive = 0`);
const nas = (id, n, name, mode, active, created) => seed(`INSERT INTO nas (id, name, nasname, shortname, ipAddress, username, password, port, secret, authMode, isActive, createdAt, updatedAt)
  VALUES ('${id}', 'Router ${id}', '192.0.2.${n}', '${id}', '127.0.0.1', 'admin', '${credential('router')}', ${PORTS.legacy[name]}, '${credential(id)}', '${mode}', ${active}, '${created}', '${old}')`);
await nas('ra_local', 211, 'local', 'local', 1, sql(Date.now() - 100 * DAY));
await nas('ra_rad', 212, 'radius', 'radius', 0, old);
await nas('ra_no', 213, 'refused', 'local', 0, old);
for (const name of ['local', 'radius', 'refused']) await tamper(`UPDATE nas SET port = ${PORTS.rust[name]} WHERE port = ${PORTS.legacy[name]}`);

await seed(`INSERT INTO pppoe_areas (id, name, isActive, createdAt, updatedAt) VALUES ('ra_area', 'Area RA', 1, '${old}', '${old}')`);
await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('ra_plan', 'Paket RA', 100000, '${old}', '${old}', 10, 10, 'grp_ra', 'MONTHS', 1)`);
await seed(`INSERT INTO admin_users (id, username, password, name, role, isActive, area_id, createdAt, updatedAt)
  VALUES ('ra_col', 'ra_col', 'x', 'Kolektor RA', 'COLLECTOR', 1, 'ra_area', '${old}', '${old}')`);
const customer = (id, routerId, o = {}) => seed(`INSERT INTO pppoe_users (id, username, password, name, phone, status, profileId, areaId, routerId, subscriptionType, postpaidIsolirMode, connectionType, expiredAt, createdAt, updatedAt)
  VALUES ('${id}', 'u-${id}', '${credential(id)}', 'Pelanggan ${id}', '', '${o.status ?? 'isolated'}', ${o.profile === null ? 'NULL' : `'ra_plan'`}, 'ra_area', ${routerId ? `'${routerId}'` : 'NULL'}, 'PREPAID', 'DUE_DATE', '${o.type ?? 'PPPOE'}', '${sql(Date.now() - 5 * DAY)}', '${old}', '${old}')`);
let n = 0;
const invoice = (user) => { n++; return seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, dueDate, createdAt, updatedAt, customerName, customerUsername, invoiceType, addonAmount)
  VALUES ('i_${user}', 'RA-${n}', '${user}', 150000, 'PENDING', '${old}', '${old}', '${old}', 'Pelanggan ${user}', 'u-${user}', 'MONTHLY', 0)`); };
const acct = (user, address, o = {}) => seed(`INSERT INTO radacct (acctsessionid, acctuniqueid, username, nasipaddress, acctstarttime, acctstoptime, calledstationid, callingstationid, acctterminatecause, framedipaddress)
  VALUES ('ra-${user}', 'ra-uniq-${user}', 'u-${user}', '${address}', '${sql(Date.now() - 2 * 3_600_000)}', NULL, '', '${o.mac ?? ''}', '', '${o.ip ?? ''}')`);

await customer('ra_ppp', 'ra_local'); await acct('ra_ppp', '192.0.2.211', { ip: '10.7.0.1', mac: 'AA:BB:CC:00:11:22' });
await customer('ra_new', 'ra_local');                                       // no secret on the router, no radacct row
await customer('ra_hot', 'ra_local', { type: 'HOTSPOT' });
await customer('ra_hotnew', 'ra_local', { type: 'HOTSPOT' });
await customer('ra_radius', 'ra_rad'); await acct('ra_radius', '192.0.2.212', { ip: '10.7.0.4' });
await customer('ra_nort', null);                                            // the newest active router is asked
await customer('ra_dead', 'ra_no'); await acct('ra_dead', '192.0.2.213');
await customer('ra_on', 'ra_local', { status: 'active' });                  // not cut off: the router is left alone
await customer('ra_prom', 'ra_local', { type: 'HOTSPOT' });                 // the promise route writes a PPP secret even so
await customer('ra_prad', 'ra_rad');
await customer('ra_pbare', 'ra_local', { profile: null });
const PAY = ['ra_ppp', 'ra_new', 'ra_hot', 'ra_hotnew', 'ra_radius', 'ra_nort', 'ra_dead', 'ra_on'];
for (const id of PAY) await invoice(id);

const cookie = `collector-token=${await mint('ra_col')}`;
const pay = (id) => ({ method: 'POST', path: '/api/collector/mark-paid', cookie, body: { invoiceId: `i_${id}`, paymentMethod: 'cash' }, note: id, expect: { status: 200, success: true } });
const promise = (id) => ({ method: 'POST', path: '/api/collector/promise', cookie, body: { userId: id, promiseDate: '2099-01-05T10:00:00Z', latitude: -6.2, longitude: 106.8 }, note: id, expect: { status: 201, success: true }, future: ['promiseDate'] });

// The router work is not awaited by either backend: wait until nothing new has arrived for three seconds.
const settle = async () => {
  for (let quiet = 0, last = '', i = 0; quiet < 6 && i < 120; i++) {
    await new Promise((r) => setTimeout(r, 500));
    const now = JSON.stringify(heard);
    quiet = now === last ? quiet + 1 : 0;
    last = now;
  }
};
const packets = (side) => {
  try {
    return readFileSync(`${process.env.RADCLIENT_LOGS}/${side}`, 'utf8').split('--end--\n').filter(Boolean).sort();
  } catch { return []; }
};
let seen = { legacy: 0, rust: 0 };
let sent = { legacy: [], rust: [] };
// What one request made a backend do: connections in any order, commands within one in order.
const step = async (request) => {
  await scenario(request.path, [request]);
  await settle();
  const fresh = {};
  const coa = {};
  for (const side of ['legacy', 'rust']) {
    fresh[side] = heard[side].slice(seen[side]).map((c) => JSON.stringify(c)).sort();
    seen[side] = heard[side].length;
    const all = packets(side);
    coa[side] = all.filter((p) => !sent[side].includes(p));
    sent[side] = all;
  }
  check(`perintah router (${request.note})`, fresh.legacy, fresh.rust);
  check(`paket CoA (${request.note})`, coa.legacy, coa.rust);
  return { commands: fresh.legacy.join('\n'), coa: coa.legacy.join('\n') };
};
// What the legacy side must have done, so a case cannot pass by both sides doing nothing.
const must = (id, got, commands, coa) => {
  for (const text of commands) if (!got.commands.includes(text)) weak(`${id}: legacy did not send ${text}`);
  if (coa !== undefined && Boolean(got.coa) !== coa) weak(`${id}: legacy ${coa ? 'sent no' : 'sent a'} CoA packet`);
};

must('ra_ppp', await step(pay('ra_ppp')), [`/ppp/secret/set =.id=*A =disabled=no =profile=grp_ra =password=${credential('ra_ppp')}`, '/ppp/active/remove =.id=*1', '/ppp/active/remove =.id=*2'], true);
must('ra_new', await step(pay('ra_new')), ['/ppp/secret/add =name=u-ra_new', '/ppp/active/remove =.id=*3'], false);
must('ra_hot', await step(pay('ra_hot')), ['/ip/hotspot/user/set =.id=*H1', '/ip/hotspot/active/remove =.id=*9'], false);
must('ra_hotnew', await step(pay('ra_hotnew')), ['/ip/hotspot/user/add =name=u-ra_hotnew']);
must('ra_radius', await step(pay('ra_radius')), ['/ppp/active/remove =.id=*4'], true);
must('ra_nort', await step(pay('ra_nort')), ['/ppp/active/remove =.id=*5'], false);
must('ra_dead', await step(pay('ra_dead')), ['/login'], true);
const quiet = await step(pay('ra_on'));
if (quiet.commands || quiet.coa) weak(`ra_on: legacy touched the router for a customer who was not cut off: ${quiet.commands}`);
must('ra_prom', await step(promise('ra_prom')), [`/ppp/secret/set =.id=*B =disabled=no =profile=grp_ra =password=${credential('ra_prom')}`, '/ppp/active/remove =.id=*6'], false);
must('ra_prad', await step(promise('ra_prad')), []);
must('ra_pbare', await step(promise('ra_pbare')), []);

await compareTables(['pppoe_users', 'radcheck', 'radusergroup', 'radreply']);
const { PrismaClient } = await import('@prisma/client');
const radacct = async (database) => {
  const url = new URL(process.env.DATABASE_URL);
  url.pathname = `/${database}`;
  const client = new PrismaClient({ datasourceUrl: url.href });
  const found = await client.$queryRawUnsafe(`SELECT username, acctstoptime, acctterminatecause, acctsessiontime, TIMESTAMPDIFF(SECOND, UTC_TIMESTAMP(), acctstoptime) AS age FROM radacct WHERE acctuniqueid LIKE 'ra-uniq-%' ORDER BY username`);
  await client.$disconnect();
  return found.map((r) => ({
    user: r.username,
    stopped: r.acctstoptime !== null,
    cause: r.acctterminatecause,
    stoppedNow: r.acctstoptime === null ? null : Math.abs(Number(r.age)) < 600,
    hours: r.acctsessiontime === null ? null : Math.round(Number(r.acctsessiontime) / 3600),
  }));
};
const [legacyRows, rustRows] = [await radacct(fixtures.database), await radacct(fixtures.rustDatabase)];
check('baris radacct', legacyRows, rustRows);
if (legacyRows.filter((r) => r.stopped).length !== 3) weak(`legacy closed ${legacyRows.filter((r) => r.stopped).length} of 3 radacct rows: ${JSON.stringify(legacyRows)}`);
await finish();
