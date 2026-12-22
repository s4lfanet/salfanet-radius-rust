// POST /api/cron, job auto_stop, on both backends, each on its own copy of the database, with stand-ins for the
// routers, `radclient` and the WhatsApp gateway. Compared: the responses, the RouterOS API commands, the CoA packets,
// the messages to the gateway and the rows left behind. No real MikroTik, FreeRADIUS or gateway is used.
import { randomBytes } from 'node:crypto';
import { createServer } from 'node:http';
import { readFileSync } from 'node:fs';
import { PrismaClient } from '@prisma/client';
import { DONE, router, row } from './standin-router.mjs';
import { bases, check, compareTables, finish, scenario, seed, tamper, weak } from './write-diff.mjs';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const made = new Map();
const credential = (who) => made.get(who) ?? made.set(who, randomBytes(9).toString('hex')).get(who);
const DAY = 86_400_000;
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const started = sql(Date.now() - 1000);
const old = sql(Date.now() - 200 * DAY);

// ── Stand-ins ──
const heard = { legacy: [], rust: [] };
const SECRETS = [{ '.id': '*A', name: 'u-as_ppp', disabled: 'true', profile: 'x' }, { '.id': '*C', name: 'u-as_post', disabled: 'false' }];
const HOTSPOT = [{ '.id': '*H1', name: 'u-as_hot' }];
const PPP = [{ '.id': '*1', name: 'u-as_ppp' }, { '.id': '*2', name: 'u-as_new' }, { '.id': '*3', name: 'u-as_radius' }, { '.id': '*4', name: 'u-as_post' }];
const ACTIVE = [{ '.id': '*9', user: 'u-as_hot' }];
const answer = (command, rest) => {
  const filters = rest.filter((w) => w.startsWith('?')).map((w) => w.slice(1).split('='));
  const list = (rows) => [...rows.filter((r) => filters.every(([k, ...v]) => r[k] === v.join('='))).map(row), DONE];
  if (command === '/ppp/secret/print') return list(SECRETS);
  if (command === '/ip/hotspot/user/print') return list(HOTSPOT);
  if (command === '/ppp/active/print') return list(PPP);
  if (command === '/ip/hotspot/active/print') return list(ACTIVE);
  return [DONE];
};
const refuse = (command) => (command === '/login' ? [['!trap', '=message=invalid user name or password (6)'], DONE] : [DONE]);
const PORTS = { legacy: { local: 28751, radius: 28752, refused: 28753 }, rust: { local: 28761, radius: 28762, refused: 28763 } };
for (const [side, ports] of Object.entries(PORTS)) {
  await router(heard, side, 'local', ports.local, answer);
  await router(heard, side, 'radius', ports.radius, answer);
  await router(heard, side, 'refused', ports.refused, refuse);
}
const messages = { legacy: [], rust: [] };
const gateway = createServer((req, res) => {
  let body = '';
  req.on('data', (chunk) => { body += chunk; });
  req.on('end', () => {
    messages[req.headers['user-agent'] === 'salfanet-radius' ? 'rust' : 'legacy'].push(`${req.method} ${req.url} ${body}`);
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end(JSON.stringify({ status: true }));
  });
});
await new Promise((done) => gateway.listen(3203, '127.0.0.1', done));

// ── The data ──
await seed(`UPDATE pppoe_users SET autoIsolationEnabled = 0`);
await seed(`UPDATE nas SET isActive = 0`);
await seed(`DELETE FROM cron_lock`);
await seed(`DELETE FROM whatsapp_providers`);
await seed(`DELETE FROM whatsapp_history`);
await seed(`DELETE FROM whatsapp_templates WHERE type = 'account-stopped'`);
await seed(`INSERT INTO whatsapp_providers (id, name, type, apiKey, apiUrl, isActive, priority, createdAt, updatedAt)
  VALUES ('as_wa', 'Uji', 'fonnte', '${credential('gateway')}', 'http://127.0.0.1:3203/send', 1, 0, '${old}', '${old}')`);
const NAMES = ['customerName', 'customerId', 'username', 'profileName', 'area', 'address', 'companyName', 'companyPhone', 'lain'];
await seed(`INSERT INTO whatsapp_templates (id, name, type, message, isActive, createdAt, updatedAt)
  VALUES ('as_tpl', 'Akun dihentikan', 'account-stopped', '${NAMES.map((k) => `${k}={{${k}}}`).join('\\n')}\\n{{ username }}', 1, '${old}', '${old}')`);
await seed(`UPDATE companies SET name = 'ISP Uji', phone = '0811-22'`);
const nas = (id, n, name, mode, active) => seed(`INSERT INTO nas (id, name, nasname, shortname, ipAddress, username, password, port, secret, authMode, isActive, createdAt, updatedAt)
  VALUES ('${id}', 'Router ${id}', '192.0.2.${n}', '${id}', '127.0.0.1', 'admin', '${credential('router')}', ${PORTS.legacy[name]}, '${credential(id)}', '${mode}', ${active}, '${old}', '${old}')`);
await nas('as_local', 231, 'local', 'local', 1);
await nas('as_rad', 232, 'radius', 'radius', 0);
await nas('as_no', 233, 'refused', 'local', 0);
for (const name of ['local', 'radius', 'refused']) await tamper(`UPDATE nas SET port = ${PORTS.rust[name]} WHERE port = ${PORTS.legacy[name]}`);
await seed(`INSERT INTO pppoe_areas (id, name, isActive, createdAt, updatedAt) VALUES ('as_area', 'Area AS', 1, '${old}', '${old}')`);
await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('as_plan', 'Paket AS', 100000, '${old}', '${old}', 10, 10, 'grp_as', 'MONTHS', 1)`);

const ago = (days) => sql(Date.now() - days * DAY);
const customer = (id, routerId, o = {}) => seed(`INSERT INTO pppoe_users (id, username, password, name, phone, address, customer_id, status, profileId, areaId, routerId, subscriptionType, connectionType, autoIsolationEnabled, expiredAt, createdAt, updatedAt)
  VALUES ('${id}', 'u-${id}', '${credential(id)}', '${o.name ?? `Pelanggan ${id}`}', '${o.phone ?? '081234567'}', ${o.address ? `'${o.address}'` : 'NULL'}, ${o.cid ? `'${o.cid}'` : 'NULL'}, '${o.status ?? 'isolated'}', 'as_plan', 'as_area',
  ${routerId ? `'${routerId}'` : 'NULL'}, '${o.sub ?? 'PREPAID'}', '${o.type ?? 'PPPOE'}', ${o.auto ?? 1}, '${o.expires ?? ago(45)}', '${old}', '${o.touched ?? ago(40)}')`);
let n = 0;
const invoice = (user, status, due) => { n++; return seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, dueDate, createdAt, updatedAt, invoiceType, addonAmount)
  VALUES ('as_i${n}', 'AS-${n}', '${user}', 150000, '${status}', '${due}', '${old}', '${old}', 'MONTHLY', 0)`); };
const leave = (user, status) => seed(`INSERT INTO suspend_requests (id, userId, status, startDate, endDate, requestedAt, updatedAt)
  VALUES ('as_s_${user}', '${user}', '${status}', '${old}', '${ago(-30)}', '${old}', '${old}')`);
const acct = (user, address, ip) => seed(`INSERT INTO radacct (acctsessionid, acctuniqueid, username, nasipaddress, acctstarttime, acctstoptime, calledstationid, callingstationid, acctterminatecause, framedipaddress)
  VALUES ('as-${user}', 'as-uniq-${user}', 'u-${user}', '${address}', '${ago(0.1)}', NULL, '', '', '', '${ip}')`);
const radius = async (user, nasId) => {
  const id = nasId ? `'${nasId}'` : 'NULL';
  await seed(`INSERT INTO radcheck (username, attribute, op, value, nas_identifier) VALUES ('u-${user}', 'Cleartext-Password', ':=', '${credential(user)}', ${id})`);
  await seed(`INSERT INTO radusergroup (username, groupname, priority, nas_identifier) VALUES ('u-${user}', 'isolir', 1, ${id})`);
  await seed(`INSERT INTO radreply (username, attribute, op, value, nas_identifier) VALUES ('u-${user}', 'Mikrotik-Rate-Limit', ':=', '64k/64k', ${id})`);
};

await customer('as_ppp', 'as_local', { cid: 'AS001', address: 'Jl. Melati 2' }); await radius('as_ppp', 'as_local'); await radius('as_ppp', 'as_rad'); await acct('as_ppp', '192.0.2.231', '10.6.1.1'); // rows of another router stay
await customer('as_new', 'as_local');                                                          // no secret on the router
await customer('as_hot', 'as_local', { type: 'HOTSPOT', phone: '' });
await customer('as_hotnew', 'as_local', { type: 'HOTSPOT' });
await customer('as_static', 'as_local', { type: 'STATIC_IP' });
await customer('as_radius', 'as_rad'); await radius('as_radius', 'as_rad'); await acct('as_radius', '192.0.2.232', '10.6.1.3');
await customer('as_nort', null, { name: '' }); await radius('as_nort', null); await radius('as_nort', 'as_rad');
await customer('as_dead', 'as_no');
await customer('as_asked', 'as_local'); await leave('as_asked', 'PENDING');                    // leave not approved
await customer('as_leave', 'as_local'); await leave('as_leave', 'APPROVED');
await customer('as_recent', 'as_local', { touched: ago(5) });
await customer('as_fresh', 'as_local', { expires: ago(10) });
await customer('as_off', 'as_local', { auto: 0 });
await customer('as_active', 'as_local', { status: 'active' });
await customer('as_post', 'as_local', { sub: 'POSTPAID' }); await invoice('as_post', 'OVERDUE', ago(40));
await customer('as_young', 'as_local', { sub: 'POSTPAID' }); await invoice('as_young', 'OVERDUE', ago(10));
await customer('as_pend', 'as_local', { sub: 'POSTPAID' }); await invoice('as_pend', 'PENDING', ago(40));

// ── The runs ──
const secret = { 'x-cron-secret': process.env.CRON_SECRET };
const post = (note, expect, extra = {}) => ({ method: 'POST', path: '/api/cron', body: { type: 'auto_stop' }, note, expect, ...extra });
const radclient = (side) => {
  try { return readFileSync(`${process.env.RADCLIENT_LOGS}/${side}`, 'utf8').split('--end--\n').filter(Boolean).sort(); } catch { return []; }
};
const effects = () => {
  const sorted = (side) => heard[side].map((c) => JSON.stringify(c)).sort();
  check('perintah router', sorted('legacy'), sorted('rust'));
  check('paket CoA', radclient('legacy'), radclient('rust'));
  check('pesan WhatsApp', [...messages.legacy].sort(), [...messages.rust].sort());
  return { commands: sorted('legacy').join('\n'), coa: radclient('legacy'), messages: messages.legacy };
};

await scenario('auto stop', [post('dari cron runner', { status: 200, success: true, 'result.total': 10, 'result.stopped': 10 }, { headers: secret })]);
const first = effects();
for (const text of [
  '/ppp/secret/set =.id=*A =disabled=yes', '/ppp/secret/add =name=u-as_new', '/ppp/active/remove =.id=*1',
  '/ip/hotspot/user/set =.id=*H1 =disabled=yes', '/ip/hotspot/user/add =name=u-as_hotnew', '/ip/hotspot/active/remove =.id=*9',
]) if (!first.commands.includes(text)) weak(`legacy did not send ${text}`);
if (!first.coa.length) weak('legacy sent no CoA packet');
if (first.messages.length !== 9) weak(`legacy sent ${first.messages.length} WhatsApp messages, expected 9`);
await scenario('auto stop: tidak ada lagi', [post('jalan kedua', { status: 200, 'result.total': 0 }, { headers: secret })]);

await customer('as_manual', 'as_local', { phone: '' });
await scenario('auto stop: manual oleh super admin', [post('tombol di panel', { status: 200, success: true, 'result.stopped': 1 }, { actor: 'super' })]);
effects();

await compareTables(['pppoe_users', 'radcheck', 'radusergroup', 'radreply']);
await compareTables(['whatsapp_history'], { unordered: ['whatsapp_history'] });
const kept = async (database) => {
  const url = new URL(process.env.DATABASE_URL);
  url.pathname = `/${database}`;
  const client = new PrismaClient({ datasourceUrl: url.href });
  const history = await client.$queryRawUnsafe(`SELECT jobType, status, result, error, completedAt IS NOT NULL AS done, duration IS NOT NULL AS timed FROM cron_history WHERE startedAt >= '${started}'`);
  const log = await client.$queryRawUnsafe(`SELECT userId, username, userRole, action, description, module, status, metadata, createdAt >= '${started}' AS fresh FROM activity_logs WHERE action = 'auto_stop' AND metadata LIKE '%as\\_%' ORDER BY description`);
  const sessions = await client.$queryRawUnsafe(`SELECT username, acctstoptime IS NOT NULL AS stopped, acctterminatecause AS cause FROM radacct WHERE acctuniqueid LIKE 'as-uniq-%' ORDER BY username`);
  const locks = await client.$queryRawUnsafe(`SELECT job_key FROM cron_lock`);
  await client.$disconnect();
  return JSON.parse(JSON.stringify({ history, log, sessions, locks }, (_, v) => (typeof v === 'bigint' ? Number(v) : v)));
};
const [legacy, rust] = [await kept(fixtures.database), await kept(fixtures.rustDatabase)];
check('cron_history, activity_logs, radacct, cron_lock', legacy, rust);
if (legacy.history.length !== 1) weak(`legacy wrote ${legacy.history.length} history rows for one manual run`);
if (legacy.log.length !== 11) weak(`legacy logged ${legacy.log.length} stops, expected 11`);
await finish();
