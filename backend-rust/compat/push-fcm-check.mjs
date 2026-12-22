// The phone pushes of the Rust backend, against a stand-in for Google on this machine. This is a check of Rust alone:
// firebase-admin's addresses are fixed, so the legacy side cannot be pointed here. What is expected below was read
// from fcm-push.service.ts, and the rows both backends write are compared in the other scripts.
// The service account's key is made here, for this run only. No push reaches a real phone.
import { createServer } from 'node:http';
import { createPublicKey, generateKeyPairSync, verify } from 'node:crypto';
import { mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { PrismaClient } from '@prisma/client';
import { SignJWT } from 'jose';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const database = new URL(process.env.DATABASE_URL);
if (!['127.0.0.1', 'localhost'].includes(database.hostname)) throw new Error('local databases only');
const db = new PrismaClient();
const run = (text) => db.$executeRawUnsafe(text);
const RUST = process.env.RUST_URL;
const DIR = process.env.FIREBASE_CONFIG_DIR;
let failures = 0;
const check = (label, expected, actual) => {
  const [x, y] = [JSON.stringify(expected), JSON.stringify(actual)];
  if (x === y) return console.log(`ok   ${label}`);
  failures++;
  console.log(`FAIL ${label}\n  expected: ${x}\n  actual:   ${y}`);
};

// ── The stand-in: signs in one account, then takes messages. The device token chooses the answer. ──
const { privateKey, publicKey } = generateKeyPairSync('rsa', { modulusLength: 2048 });
const EMAIL = 'push@salfa-uji.iam.gserviceaccount.com';
let signIns = 0;
let badSignIns = 0;
let messages = [];
const tries = {};
const google = createServer((req, res) => {
  let body = '';
  req.on('data', (chunk) => { body += chunk; });
  req.on('end', () => {
    const answer = (status, value) => { res.writeHead(status, { 'content-type': 'application/json' }); res.end(JSON.stringify(value)); };
    if (req.url === '/token') {
      const [head, claims, signature] = new URLSearchParams(body).get('assertion').split('.');
      const c = JSON.parse(Buffer.from(claims, 'base64url'));
      const good = verify('RSA-SHA256', Buffer.from(`${head}.${claims}`), createPublicKey(publicKey), Buffer.from(signature, 'base64url'))
        && c.iss === EMAIL && c.aud === 'https://oauth2.googleapis.com/token' && c.scope === 'https://www.googleapis.com/auth/firebase.messaging' && c.exp - c.iat === 3600;
      if (!good) { badSignIns++; return answer(400, { error: 'invalid_grant' }); }
      signIns++;
      return answer(200, { access_token: `akses-${signIns}`, expires_in: 3600 });
    }
    const { message } = JSON.parse(body);
    const { token } = message;
    tries[token] = (tries[token] ?? 0) + 1;
    if (token.startsWith('sibuk') && tries[token] < 3) return answer(503, { error: { status: 'UNAVAILABLE' } });
    messages.push({ url: req.url, authorization: req.headers.authorization, message });
    if (token.startsWith('mati')) return answer(404, { error: { status: 'NOT_FOUND', details: [{ '@type': 'type.googleapis.com/google.firebase.fcm.v1.FcmError', errorCode: 'UNREGISTERED' }] } });
    if (token.startsWith('rusak')) return answer(400, { error: { status: 'INVALID_ARGUMENT', details: [{ errorCode: 'INVALID_ARGUMENT' }] } });
    return answer(200, { name: 'projects/x/messages/1' });
  });
});
await new Promise((done) => google.listen(3401, '127.0.0.1', done));
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));
/** Everything sent since the last look, once `count` have come and nothing more follows. */
const taken = async (count) => {
  for (let i = 0; i < 100 && messages.length < count; i++) await sleep(100);
  await sleep(700);
  const got = messages.sort((a, b) => (a.message.token < b.message.token ? -1 : 1));
  messages = [];
  return got;
};

const DAY = 86_400_000;
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const old = sql(Date.now() - 200 * DAY);
const later = sql(Date.now() + DAY);
for (const app of ['admin', 'collector', 'customer', 'technician', 'agent']) await run(`DELETE FROM ${app}_push_tokens`);
await run(`INSERT INTO pppoe_areas (id, name, isActive, createdAt, updatedAt) VALUES ('fc_area', 'Area FC', 1, '${old}', '${old}')`);
const admin = (id, role, active = 1) => run(`INSERT INTO admin_users (id, username, password, name, role, isActive, area_id, createdAt, updatedAt) VALUES ('${id}', '${id}', 'x', 'Nama ${id}', '${role}', ${active}, 'fc_area', '${old}', '${old}')`);
await admin('fc_super', 'SUPER_ADMIN');
await admin('fc_off', 'SUPER_ADMIN', 0);
await admin('fc_may', 'FINANCE');
await admin('fc_maynot', 'FINANCE');
await admin('fc_col', 'COLLECTOR');
await admin('fc_col2', 'COLLECTOR');
await run(`INSERT IGNORE INTO permissions (id, \`key\`, name, category, isActive, createdAt, updatedAt) VALUES ('fc_perm', 'notifications.view', 'Lihat notifikasi', 'notifications', 1, '${old}', '${old}'), ('fc_perm2', 'fc.other', 'Lain', 'x', 1, '${old}', '${old}')`);
const [{ id: view }] = await db.$queryRawUnsafe("SELECT id FROM permissions WHERE `key` = 'notifications.view'");
await run(`INSERT INTO user_permissions (id, userId, permissionId, createdAt) VALUES ('fc_up1', 'fc_may', '${view}', '${old}'), ('fc_up2', 'fc_maynot', 'fc_perm2', '${old}')`);
await run(`INSERT INTO pppoe_users (id, username, password, name, phone, address, status, areaId, createdAt, updatedAt) VALUES ('fc_u', 'u-fc', 'pw', 'Budi', '', 'Jl. Mawar 1', 'active', 'fc_area', '${old}', '${old}')`);
await run(`INSERT INTO customer_sessions (id, userId, phone, token, verified, expiresAt, createdAt, updatedAt) VALUES ('fc_s', 'fc_u', '0', 'sesi-fc', 1, '${later}', '${old}', '${old}')`);
const token = (app, owner, id, value) => run(`INSERT INTO ${app}_push_tokens (id, ${owner}, token, platform, createdAt, lastUsedAt) VALUES ('fc_${value}', '${id}', '${value}', 'android', '${old}', '${old}')`);
await token('admin', 'adminId', 'fc_super', 'a-super');
await token('admin', 'adminId', 'fc_off', 'a-nonaktif');
await token('admin', 'adminId', 'fc_may', 'a-boleh');
await token('admin', 'adminId', 'fc_maynot', 'a-tidak-boleh');
await token('customer', 'userId', 'fc_u', 'c-satu');
await token('customer', 'userId', 'fc_u', 'mati-c');
await token('customer', 'userId', 'fc_u', 'rusak-c');
await token('customer', 'userId', 'fc_u', 'sibuk-c');
await token('collector', 'collectorId', 'fc_col', 'k-satu');
await token('collector', 'collectorId', 'fc_col2', 'k-lain');
const [technician] = await db.$queryRawUnsafe('SELECT id FROM technicians LIMIT 1');
await token('technician', 'technicianId', technician.id, 't-satu');

const cookie = `collector-token=${await new SignJWT({ id: 'fc_col', role: 'collector', type: 'admin_user' }).setProtectedHeader({ alg: 'HS256' }).setIssuedAt().setExpirationTime('1h').sign(new TextEncoder().encode(fixtures.secrets.portal))}`;
const call = async (method, path, body, headers) => {
  const response = await fetch(RUST + path, { method, headers: { 'content-type': 'application/json', ...headers }, body: body && JSON.stringify(body) });
  return response.status;
};
const ticket = (subject) => call('POST', '/api/customer/tickets', { subject, description: 'x' }, { authorization: 'Bearer sesi-fc' });
const rows = async (table) => (await db.$queryRawUnsafe(`SELECT token FROM ${table}_push_tokens ORDER BY token`)).map((r) => r.token);

// 1. No service account yet: the request works, nothing is sent.
rmSync(DIR, { recursive: true, force: true });
mkdirSync(DIR, { recursive: true });
check('tanpa service account: tiket tetap dibuat', 201, await ticket('Tanpa akun'));
check('tanpa service account: tidak ada push', [], await taken(0));

// 2. The file is uploaded while the server runs.
writeFileSync(`${DIR}/service-account.json`, JSON.stringify({ type: 'service_account', project_id: 'salfa-uji', client_email: EMAIL, private_key: privateKey.export({ type: 'pkcs8', format: 'pem' }) }), { mode: 0o600 });
check('tiket baru', 201, await ticket('Internet mati'));
let got = await taken(3);
const [bell] = await db.$queryRawUnsafe("SELECT id, message, link FROM notifications WHERE type = 'new_ticket' ORDER BY createdAt DESC LIMIT 1");
check('tiket baru: admin yang boleh dan semua teknisi', ['a-boleh', 'a-super', 't-satu'], got.map((m) => m.message.token));
check('tiket baru: alamat dan kunci akses', ['/v1/projects/salfa-uji/messages:send', 'Bearer akses-1'], [got[0]?.url, got[0]?.authorization]);
check('tiket baru: isi untuk admin', {
  token: 'a-boleh', notification: { title: 'Tiket Baru dari Pelanggan', body: bell.message },
  data: { url: '/admin', tag: 'new_ticket', type: 'new_ticket', notificationId: bell.id, link: bell.link },
  android: { priority: 'high', notification: { channel_id: 'salfanet_admin_v2', sound: 'notif_simple' } },
}, got[0]?.message);
check('tiket baru: isi untuk teknisi', { title: '🎫 Tiket Baru dari Pelanggan', url: '/technician/tickets', tag: 'new-ticket', channel: 'salfanet_technician_v2' },
  { title: got[2]?.message.notification.title, url: got[2]?.message.data.url, tag: got[2]?.message.data.tag, channel: got[2]?.message.android.notification.channel_id });

// 3. A promise to pay: admin and customer; one customer token is dead, one malformed, one answered on the third try.
check('janji bayar', 201, await call('POST', '/api/collector/promise', { userId: 'fc_u', promiseDate: '2099-01-05', latitude: -6, longitude: 106 }, { cookie }));
got = await taken(6);
check('janji bayar: admin dan semua HP pelanggan', ['a-boleh', 'a-super', 'c-satu', 'mati-c', 'rusak-c', 'sibuk-c'], got.map((m) => m.message.token));
check('janji bayar: isi untuk pelanggan', {
  notification: { title: 'Janji Bayar Tercatat', body: 'Janji bayar Anda tercatat sampai 05 Jan 2099. Mohon lunasi sebelum tanggal itu agar layanan tidak diisolir.' },
  data: { url: '/customer', tag: 'info', type: 'info', customerName: 'Budi', customerAddress: 'Jl. Mawar 1' }, channel: 'salfanet_customer_v2',
}, { notification: got[2]?.message.notification, data: got[2]?.message.data, channel: got[2]?.message.android.notification.channel_id });
check('janji bayar: dicoba ulang saat Google sibuk', 3, tries['sibuk-c']);
check('hanya token mati yang dihapus', ['c-satu', 'rusak-c', 'sibuk-c'], await rows('customer'));
check('token admin tidak disentuh', 4, (await rows('admin')).length);

// 4. A removal task of an active customer is cancelled by the list: its technician and its collector only.
await run(`INSERT INTO ont_removal_tasks (id, username, assigned_technician_id, assigned_collector_id, status, created_by_id, createdAt, updatedAt) VALUES ('fc_t', 'u-fc', '${technician.id}', 'fc_col', 'PENDING', 'fc_super', '${old}', '${old}')`);
check('daftar cabut ONT', 200, await call('GET', '/api/collector/ont-removals', undefined, { cookie }));
got = (await taken(2)).filter((m) => m.message.notification.body.includes('u-fc'));
check('cabut ONT batal: kolektor dan teknisi yang ditugaskan', [['k-satu', '/collector/ont', 'collector-ont-task-cancelled', 'salfanet_collector_v2'], ['t-satu', '/technician/ont-removal-tasks', 'ont-task-cancelled', 'salfanet_technician_v2']],
  got.map(({ message: m }) => [m.token, m.data.url, m.data.tag, m.android.notification.channel_id]));

check('masuk ke Google sekali saja', [1, 0], [signIns, badSignIns]);
await db.$disconnect();
google.closeAllConnections();
google.close();
rmSync(DIR, { recursive: true, force: true });
console.log(failures ? `${failures} failure(s)` : 'no failures');
process.exit(failures ? 1 : 0);
