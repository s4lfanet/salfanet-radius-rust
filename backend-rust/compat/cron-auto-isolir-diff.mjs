// POST /api/cron, job pppoe_auto_isolir, on both backends, each on its own copy of the database, with stand-ins for
// the routers, `radclient` and the WhatsApp gateway. Compared: the responses, the RouterOS API commands, the CoA
// packets, the messages to the gateway and the rows left behind. No real MikroTik, FreeRADIUS or gateway is used.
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
const SECRETS = [{ '.id': '*A', name: 'u-ai_ppp', disabled: 'true', profile: 'x' }, { '.id': '*C', name: 'u-ai_post', disabled: 'false' }];
const HOTSPOT = [{ '.id': '*H1', name: 'u-ai_hot' }];
const PPP = [{ '.id': '*1', name: 'u-ai_ppp' }, { '.id': '*2', name: 'u-ai_new' }, { '.id': '*3', name: 'u-ai_radius' }, { '.id': '*4', name: 'u-ai_post' }];
const ACTIVE = [{ '.id': '*9', user: 'u-ai_hot' }];
const LISTED = [{ '.id': '*L', list: 'isolir', address: '10.6.0.2' }];
const answer = (command, rest) => {
  const filters = rest.filter((w) => w.startsWith('?')).map((w) => w.slice(1).split('='));
  const list = (rows) => [...rows.filter((r) => filters.every(([k, ...v]) => r[k] === v.join('='))).map(row), DONE];
  if (command === '/ppp/secret/print') return list(SECRETS);
  if (command === '/ip/hotspot/user/print') return list(HOTSPOT);
  if (command === '/ppp/active/print') return list(PPP);
  if (command === '/ip/hotspot/active/print') return list(ACTIVE);
  if (command === '/ip/firewall/address-list/print') return list(LISTED);
  return [DONE];
};
const refuse = (command) => (command === '/login' ? [['!trap', '=message=invalid user name or password (6)'], DONE] : [DONE]);
const PORTS = { legacy: { local: 28731, radius: 28732, refused: 28733 }, rust: { local: 28741, radius: 28742, refused: 28743 } };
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
await new Promise((done) => gateway.listen(3202, '127.0.0.1', done));

// ── The data ──
await seed(`UPDATE pppoe_users SET autoIsolationEnabled = 0`);
await seed(`UPDATE nas SET isActive = 0`);
await seed(`DELETE FROM cron_lock`);
await seed(`DELETE FROM whatsapp_providers`);
await seed(`DELETE FROM whatsapp_history`);
await seed(`DELETE FROM isolation_templates`);
await seed(`INSERT INTO whatsapp_providers (id, name, type, apiKey, apiUrl, isActive, priority, createdAt, updatedAt)
  VALUES ('ai_wa', 'Uji', 'fonnte', '${credential('gateway')}', 'http://127.0.0.1:3202/send', 1, 0, '${old}', '${old}')`);
const NAMES = ['customerName', 'customerId', 'username', 'phoneNumber', 'profileName', 'area', 'address', 'expiredDate', 'gracePeriodEnd', 'totalUnpaid', 'rateLimit', 'paymentLink', 'qrCode', 'qrCodeImage', 'companyName', 'companyPhone', 'companyWhatsapp', 'companyPhoneClean', 'companyEmail', 'companyWebsite', 'lain'];
await seed(`INSERT INTO isolation_templates (id, type, name, message, isActive, createdAt, updatedAt)
  VALUES ('ai_tpl', 'whatsapp', 'Isolir', '${NAMES.map((k) => `${k}={{ ${k} }}`).join('\\n')}', 1, '${old}', '${old}')`);
await seed(`UPDATE companies SET name = 'ISP Uji', phone = '0811-22', email = 'isp@example.invalid', baseUrl = 'https://isp.example.invalid/', timezone = 'Asia/Jakarta',
  isolationEnabled = 1, gracePeriodDays = 2, isolationRateLimit = '64k/64k', isolationNotifyWhatsapp = 1, isolationNotifyEmail = 0, isolationWhatsappTemplateId = 'tidak-ada'`);
const nas = (id, n, name, mode, active, created) => seed(`INSERT INTO nas (id, name, nasname, shortname, ipAddress, username, password, port, secret, authMode, isActive, createdAt, updatedAt)
  VALUES ('${id}', 'Router ${id}', '192.0.2.${n}', '${id}', '127.0.0.1', 'admin', '${credential('router')}', ${PORTS.legacy[name]}, '${credential(id)}', '${mode}', ${active}, '${created}', '${old}')`);
await nas('ai_local', 221, 'local', 'local', 1, sql(Date.now() - 100 * DAY));
await nas('ai_rad', 222, 'radius', 'radius', 0, old);
await nas('ai_no', 223, 'refused', 'local', 0, old);
for (const name of ['local', 'radius', 'refused']) await tamper(`UPDATE nas SET port = ${PORTS.rust[name]} WHERE port = ${PORTS.legacy[name]}`);
await seed(`INSERT INTO pppoe_areas (id, name, isActive, createdAt, updatedAt) VALUES ('ai_area', 'Area AI', 1, '${old}', '${old}')`);
await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('ai_plan', 'Paket AI', 100000, '${old}', '${old}', 10, 10, 'grp_ai', 'MONTHS', 1)`);

const ago = (days) => sql(Date.now() - days * DAY);
const customer = (id, routerId, o = {}) => seed(`INSERT INTO pppoe_users (id, username, password, name, phone, address, customer_id, status, profileId, areaId, routerId, subscriptionType, postpaidIsolirMode, connectionType, autoIsolationEnabled, expiredAt, createdAt, updatedAt)
  VALUES ('${id}', 'u-${id}', '${credential(id)}', '${o.name ?? `Pelanggan ${id}`}', '${o.phone ?? '081234567'}', ${o.address ? `'${o.address}'` : 'NULL'}, ${o.cid ? `'${o.cid}'` : 'NULL'}, '${o.status ?? 'active'}', 'ai_plan', 'ai_area',
  ${routerId ? `'${routerId}'` : 'NULL'}, '${o.sub ?? 'PREPAID'}', '${o.mode ?? 'DUE_DATE'}', '${o.type ?? 'PPPOE'}', ${o.auto ?? 1}, ${o.expires === null ? 'NULL' : `'${o.expires ?? ago(10)}'`}, '${old}', '${old}')`);
let n = 0;
const invoice = (user, status, due, o = {}) => { n++; return seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, dueDate, createdAt, updatedAt, invoiceType, addonAmount, paymentLink)
  VALUES ('ai_i${n}', 'AI-${n}', '${user}', ${o.amount ?? 150000}, '${status}', '${due}', '${old}', '${old}', 'MONTHLY', 0, ${o.link ? `'${o.link}'` : 'NULL'})`); };
const acct = (user, address, ip) => seed(`INSERT INTO radacct (acctsessionid, acctuniqueid, username, nasipaddress, acctstarttime, acctstoptime, calledstationid, callingstationid, acctterminatecause, framedipaddress)
  VALUES ('ai-${user}', 'ai-uniq-${user}', 'u-${user}', '${address}', '${ago(0.1)}', NULL, '', '', '', '${ip}')`);
const radius = async (user, nasId) => {
  const id = nasId ? `'${nasId}'` : 'NULL';
  await seed(`INSERT INTO radcheck (username, attribute, op, value, nas_identifier) VALUES ('u-${user}', 'Auth-Type', ':=', 'Reject', ${id})`);
  await seed(`INSERT INTO radusergroup (username, groupname, priority, nas_identifier) VALUES ('u-${user}', 'grp_ai', 1, ${id})`);
  await seed(`INSERT INTO radreply (username, attribute, op, value, nas_identifier) VALUES ('u-${user}', 'Framed-IP-Address', ':=', '10.6.9.9', ${id})`);
};

await customer('ai_ppp', 'ai_local', { cid: 'AI001', address: 'Jl. Melati 2' }); await radius('ai_ppp', 'ai_local'); await acct('ai_ppp', '192.0.2.221', '10.6.0.1');
await invoice('ai_ppp', 'PENDING', ago(9), { link: 'https://pay.example.invalid/a b' }); await invoice('ai_ppp', 'OVERDUE', ago(40));
await customer('ai_new', 'ai_local'); await acct('ai_new', '192.0.2.221', '10.6.0.2');        // no secret; address already listed
await customer('ai_hot', 'ai_local', { type: 'HOTSPOT', phone: '' });
await customer('ai_hotnew', 'ai_local', { type: 'HOTSPOT' });
await customer('ai_static', 'ai_local', { type: 'STATIC_IP' });
await customer('ai_radius', 'ai_rad'); await radius('ai_radius', 'ai_rad'); await acct('ai_radius', '192.0.2.222', '10.6.0.3');
await customer('ai_nort', null, { name: '' }); await radius('ai_nort', null);
await customer('ai_dead', 'ai_no');
await customer('ai_recent', 'ai_local', { expires: ago(1) });                                  // inside the grace period
await customer('ai_off', 'ai_local', { auto: 0 });
await customer('ai_susp', 'ai_local', { status: 'suspended' });
await customer('ai_noexp', 'ai_local', { expires: null });
await customer('ai_post', 'ai_local', { sub: 'POSTPAID' }); await invoice('ai_post', 'OVERDUE', ago(10));
await customer('ai_prot', 'ai_local', { sub: 'POSTPAID', mode: 'PAYMENT_DATE', expires: sql(Date.now() + 5 * DAY) }); await invoice('ai_prot', 'OVERDUE', ago(10));
await customer('ai_two', 'ai_rad', { sub: 'POSTPAID', mode: 'PAYMENT_DATE', expires: sql(Date.now() + 5 * DAY) }); await invoice('ai_two', 'OVERDUE', ago(40)); await invoice('ai_two', 'OVERDUE', ago(10));
await customer('ai_pend', 'ai_local', { sub: 'POSTPAID' }); await invoice('ai_pend', 'PENDING', ago(10));

// ── The runs ──
const secret = { 'x-cron-secret': process.env.CRON_SECRET };
const post = (note, expect, extra = {}) => ({ method: 'POST', path: '/api/cron', body: { type: 'pppoe_auto_isolir' }, note, expect, ...extra });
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

await scenario('cron: akses', [
  post('tanpa apa pun', { status: 401 }),
  post('rahasia salah', { status: 401 }, { headers: { 'x-cron-secret': 'salah' } }),
  { method: 'POST', path: '/api/cron', headers: secret, body: { type: 'tidak_ada' }, note: 'job tak dikenal', expect: { status: 400 } },
]);
await scenario('cron: isolir', [post('dari cron runner', { status: 200, success: true, 'result.total': 10, 'result.isolated': 10 }, { headers: secret })]);
const first = effects();
for (const text of [
  '/ppp/secret/set =.id=*A =disabled=no =profile=isolir', '/ppp/secret/add =name=u-ai_new', '=comment=Salfanet-ai_new', '/ppp/active/remove =.id=*1',
  '/ip/hotspot/user/set =.id=*H1 =disabled=yes', '/ip/hotspot/user/add =name=u-ai_hotnew', '/ip/hotspot/active/remove =.id=*9',
  '/ip/firewall/address-list/add =list=isolir =address=10.6.0.1', '?address=10.6.0.2',
]) if (!first.commands.includes(text)) weak(`legacy did not send ${text}`);
if (!first.coa.length) weak('legacy sent no CoA packet');
if (first.messages.length !== 9) weak(`legacy sent ${first.messages.length} WhatsApp messages, expected 9`);
await scenario('cron: tidak ada lagi', [post('jalan kedua', { status: 200, 'result.total': 0 }, { headers: secret })]);

await customer('ai_manual', 'ai_local', { phone: '' });
await scenario('cron: manual oleh super admin', [post('tombol di panel', { status: 200, success: true, 'result.isolated': 1 }, { actor: 'super' })]);
effects();

await compareTables(['pppoe_users', 'radcheck', 'radusergroup', 'radreply']);
await compareTables(['customer_app_notices', 'whatsapp_history'], { unordered: ['customer_app_notices', 'whatsapp_history'] });
const kept = async (database) => {
  const url = new URL(process.env.DATABASE_URL);
  url.pathname = `/${database}`;
  const client = new PrismaClient({ datasourceUrl: url.href });
  const history = await client.$queryRawUnsafe(`SELECT jobType, status, result, error, completedAt IS NOT NULL AS done, duration IS NOT NULL AS timed FROM cron_history WHERE startedAt >= '${started}'`);
  const sessions = await client.$queryRawUnsafe(`SELECT username, acctstoptime IS NOT NULL AS stopped, acctterminatecause AS cause FROM radacct WHERE acctuniqueid LIKE 'ai-uniq-%' ORDER BY username`);
  const locks = await client.$queryRawUnsafe(`SELECT job_key FROM cron_lock`);
  await client.$disconnect();
  return JSON.parse(JSON.stringify({ history, sessions, locks }, (_, v) => (typeof v === 'bigint' ? Number(v) : v)));
};
const [legacy, rust] = [await kept(fixtures.database), await kept(fixtures.rustDatabase)];
check('cron_history, radacct, cron_lock', legacy, rust);
if (legacy.history.length !== 1) weak(`legacy wrote ${legacy.history.length} history rows for one manual run`);

// Rust alone: a job it does not have is refused, never reported as done. (The legacy side would run it.)
const other = await fetch(`${bases.rust}/api/cron`, { method: 'POST', headers: { ...secret, 'content-type': 'application/json' }, body: JSON.stringify({ type: 'disconnect_sessions' }) });
if (other.status !== 501) weak(`rust answered ${other.status} for a job it does not have`);
await finish();
