// GET /api/customer/dashboard on both backends, each on its own copy of the database, with stand-ins for the routers:
// small servers on this machine that speak the RouterOS API. No real MikroTik is involved, so this proves how both
// backends use a router's answer, not how a real router answers.
import { createServer } from 'node:net';
import { bases, check, finish, scenario, seed, weak } from './write-diff.mjs';

// ── RouterOS API: a sentence is a run of length-prefixed words, closed by an empty one ──
const word = (text) => {
  const bytes = Buffer.from(text);
  const n = bytes.length;
  return Buffer.concat([n < 0x80 ? Buffer.from([n]) : Buffer.from([0x80 | (n >> 8), n & 0xff]), bytes]);
};
const sentence = (words) => Buffer.concat([...words.map(word), Buffer.from([0])]);
const asked = {};
const router = (name, port, answer) => new Promise((done) => {
  asked[name] = 0;
  createServer((socket) => {
    let pending = Buffer.alloc(0);
    let words = [];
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
        const [command, ...rest] = words;
        words = [];
        const tag = rest.find((w) => w.startsWith('.tag='));
        const reply = (...parts) => socket.write(sentence(tag ? [parts[0], tag, ...parts.slice(1)] : parts));
        if (command === '/ppp/active/print') asked[name]++;
        for (const parts of answer(command)) reply(...parts);
      }
    });
  }).listen(port, '127.0.0.1', done);
});
const DONE = ['!done'];
const listing = (rows) => (command) => (command === '/ppp/active/print' ? [...rows.map((r) => ['!re', ...Object.entries(r).map(([k, v]) => `=${k}=${v}`)]), DONE] : [DONE]);
await router('a', 28701, listing([
  { '.id': '*1', name: 'u-cd_live', address: '10.1.0.5', uptime: '1w2d3h4m5s', 'caller-id': 'AA' },
  { '.id': '*2', name: 'u-cd_both', address: '10.1.0.6', uptime: '2h15m' },
  { '.id': '*3', name: 'u-cd_noip', address: '10.1.0.7', uptime: '30m10s' },
  { '.id': '*4', name: 'u-cd_stop', address: '10.1.0.8', uptime: '1h' },
  { '.id': '*5', name: 'u-cd_bynas', address: '10.1.0.9', uptime: '1h' },
  { '.id': '*6', name: 'u-cd_bare' },
]));
await router('b', 28702, (command) => (command === '/login' ? [['!trap', '=message=invalid user name or password (6)'], DONE] : [DONE]));
await router('d', 28704, listing([{ '.id': '*1', name: 'U-CD_NONE', address: '10.4.0.1', uptime: '5s' }]));

const DAY = 86_400_000;
const WIB = 7 * 3_600_000;
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const old = sql(Date.now() - 200 * DAY);
const lit = (v) => (v === null || v === undefined ? 'NULL' : `'${v}'`);
await seed(`UPDATE companies SET timezone = 'Asia/Jakarta'`);
await seed(`UPDATE nas SET isActive = 0`);
const nas = (id, n, port, o = {}) => seed(`INSERT INTO nas (id, name, nasname, shortname, ipAddress, username, password, port, secret, isActive, createdAt, updatedAt)
  VALUES ('${id}', 'Router ${id}', '192.0.2.${n}', '${id}', '127.0.0.1', 'admin', ${lit(o.password === undefined ? 'pw' : o.password)}, ${port}, 's-${id}', ${o.active ?? 1}, '${old}', '${old}')`);
await nas('cd_a', 201, 28701);
await nas('cd_b', 202, 28702);
await nas('cd_c', 203, 28703);                       // nothing listens there
await nas('cd_d', 204, 28704);
await nas('cd_nologin', 205, 28704, { password: null, active: 0 });
await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('cd_plan', 'Paket CD', 125000, '${old}', '${old}', 20, 10, 'grp_cd', 'MONTHS', 1)`);
const later = sql(Date.now() + DAY);
const customer = async (id, routerId, o = {}) => {
  await seed(`INSERT INTO pppoe_users (id, username, password, name, phone, email, customer_id, status, profileId, routerId, expiredAt, balance, autoRenewal, createdAt, updatedAt)
    VALUES ('${id}', 'u-${id}', 'pw', '${o.name ?? `Pelanggan ${id}`}', '0811${id}', ${lit(o.email)}, ${lit(o.cid)}, '${o.status ?? 'active'}', ${lit(o.plan)}, ${lit(routerId)}, ${lit(o.expires)}, ${o.balance ?? 0}, ${o.auto ?? 0}, '${old}', '${old}')`);
  await seed(`INSERT INTO customer_sessions (id, userId, phone, token, verified, expiresAt, createdAt, updatedAt) VALUES ('s_${id}', '${id}', '0811', 'dasbor-${id}', 1, '${later}', '${old}', '${old}')`);
};
let r = 0;
const acct = (user, start, stop, ip, o = {}) => { r++; return seed(`INSERT INTO radacct (acctsessionid, acctuniqueid, username, nasipaddress, acctstarttime, acctstoptime, acctinputoctets, acctoutputoctets, calledstationid, callingstationid, acctterminatecause, framedipaddress)
  VALUES ('cd${r}', 'cd-uniq-${r}', 'u-${user}', '${o.nas ?? '192.0.2.99'}', '${sql(start)}', ${stop ? `'${sql(stop)}'` : 'NULL'}, ${o.up ?? 0}, ${o.down ?? 0}, '', '', '', '${ip}')`); };
const now = Date.now();
await customer('cd_live', 'cd_a', { plan: 'cd_plan', email: 'a@example.invalid', cid: 'CD001', expires: later, balance: 9000, auto: 1 });
await customer('cd_both', 'cd_a'); await acct('cd_both', now - 3 * 3_600_000, null, '10.9.0.6');
await customer('cd_noip', 'cd_a'); await acct('cd_noip', now - 5 * 3_600_000, null, ' ');
await customer('cd_stale', 'cd_a'); await acct('cd_stale', now - 5 * 3_600_000, null, '10.9.0.7');
await customer('cd_stop', 'cd_a', { status: 'stop' }); await acct('cd_stop', now - 3_600_000, null, '10.9.0.8');
await customer('cd_dead', 'cd_c'); await acct('cd_dead', now - 7_200_000, null, '10.9.0.9'); await acct('cd_dead', now - 9_200_000, null, '10.9.0.1');
await customer('cd_deadoff', 'cd_c', { name: '' });
await customer('cd_refused', 'cd_b'); await acct('cd_refused', now - 7_200_000, null, '10.9.0.10');
await customer('cd_nologin', 'cd_nologin'); await acct('cd_nologin', now - 7_200_000, null, '10.9.0.11');
await customer('cd_bynas', null); await acct('cd_bynas', now - 7_200_000, null, '', { nas: '192.0.2.201' });
await customer('cd_bynas2', null); await acct('cd_bynas2', now - 7_200_000, null, '10.9.0.12', { nas: '192.0.2.204' });
await customer('cd_none', 'cd_d');                    // the router's name differs in case only
await customer('cd_bare', null);                      // every active router is asked; one lists it without address or uptime
await customer('cd_nobody', null);
const local = new Date(now + WIB);
const month = Date.UTC(local.getUTCFullYear(), local.getUTCMonth(), 1) - WIB;
await acct('cd_live', month, month + 1000, '', { up: 5_000_000_000, down: 7 });
await acct('cd_live', month - 1000, month + 1000, '', { up: 100, down: 100 });
let n = 0;
const invoice = (status, amount, due) => { n++; return seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, invoiceType, dueDate, createdAt, updatedAt, addonAmount) VALUES ('cd_i${n}', 'CDASH-${n}', 'cd_live', ${amount}, '${status}', 'MONTHLY', '${due}', '${old}', '${old}', 0)`); };
await invoice('PENDING', 100000, '2099-02-01 00:00:00');
await invoice('OVERDUE', 50000, '2099-01-01 00:00:00.500');
await invoice('PAID', 7, '2020-01-01 00:00:00');
await invoice('CANCELLED', 9, '2020-01-01 00:00:00');

const PATH = '/api/customer/dashboard';
const get = (id, note, expect) => ({ method: 'GET', path: PATH, authorization: id && `Bearer dasbor-${id}`, note, future: ['expiredAt', 'nextDueDate'], expect: { status: 200, ...expect } });
const s = (isOnline, ipAddress, startTime) => ({ 'data.session.isOnline': isOnline, 'data.session.ipAddress': ipAddress, ...(startTime === undefined ? {} : { 'data.session.startTime': startTime }) });
const at = (ms) => new Date(ms).toISOString();
await scenario('dashboard pelanggan', [
  get('', 'tanpa token', { status: 401, message: 'Unauthorized' }), get('salah', 'token salah', { status: 401, message: 'Invalid or expired token' }),
  get('cd_live', 'hanya di router', { ...s(true, '10.1.0.5'), 'data.usage.upload': 5_000_000_000, 'data.usage.download': 7, 'data.invoice.unpaidCount': 2, 'data.invoice.totalUnpaid': 150000, 'data.invoice.nextDueDate': '2099-01-01T00:00:00.500Z', 'data.user.packagePrice': 125000 }),
  get('cd_both', 'di router dan RADIUS: IP dan waktu RADIUS', s(true, '10.9.0.6', at(now - 3 * 3_600_000))),
  get('cd_noip', 'RADIUS tanpa IP: router dipercaya', s(true, '10.1.0.7')),
  get('cd_stale', 'RADIUS basi: router bilang tidak ada', s(false, null, null)),
  get('cd_stop', 'pelanggan berhenti', s(false, null, null)),
  get('cd_dead', 'router mati: RADIUS terbaru dipakai', s(true, '10.9.0.9', at(now - 7_200_000))),
  get('cd_deadoff', 'router mati, tanpa RADIUS', { ...s(false, null, null), 'data.user.name': 'u-cd_deadoff', 'data.user.profileName': 'Unknown' }),
  get('cd_refused', 'router menolak login: RADIUS dipakai', s(true, '10.9.0.10')),
  get('cd_nologin', 'router tanpa kata sandi: RADIUS dipakai', s(true, '10.9.0.11')),
  get('cd_bynas', 'router dari alamat NAS', s(true, '10.1.0.9')),
  get('cd_bynas2', 'router dari alamat NAS: tidak ada di sana', s(false, null, null)),
  get('cd_none', 'nama beda huruf besar', s(false, null, null)),
  get('cd_bare', 'semua router ditanya, sesi tanpa alamat', s(true, null, null)),
  get('cd_nobody', 'semua router ditanya, tidak ada', s(false, null, null)),
]);
if (!asked.a || !asked.d) weak(`the stand-in routers were not asked: ${JSON.stringify(asked)}`);

// startTime from the router's uptime: masked above, so checked here against the clock.
for (const [id, seconds] of [['cd_live', 604_800 + 2 * 86_400 + 3 * 3600 + 4 * 60 + 5], ['cd_noip', 1810]]) {
  const off = async (base) => {
    const body = await (await fetch(base + PATH, { headers: { authorization: `Bearer dasbor-${id}` } })).json();
    return Math.abs(Date.now() - seconds * 1000 - Date.parse(body.data.session.startTime)) < 25_000;
  };
  const [legacy, rust] = [await off(bases.legacy), await off(bases.rust)];
  if (!legacy) weak(`${id}: the legacy start time does not follow the uptime`);
  check(`waktu mulai dari uptime router (${id})`, legacy, rust);
}
await finish();
process.exit(process.exitCode ?? 0);
