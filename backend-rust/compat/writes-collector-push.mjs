// POST and DELETE /api/collector/push-token on both backends, each on its own copy of the database.
// Compared: the responses and the collector_push_tokens rows left behind, with lastUsedAt.
// Only the storage is compared: Rust sends no FCM.
import { readFileSync } from 'node:fs';
import { SignJWT } from 'jose';
import { compareTables, compareTimes, finish, scenario, seed } from './write-diff.mjs';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const mint = (id) => new SignJWT({ id, role: 'collector', type: 'admin_user' }).setProtectedHeader({ alg: 'HS256' })
  .setIssuedAt().setExpirationTime('1h').sign(new TextEncoder().encode(fixtures.secrets.portal));
const as = async (id) => `collector-token=${await mint(id)}`;

const old = new Date(Date.now() - 200 * 86_400_000).toISOString().replace('T', ' ').slice(0, 23);
const PATH = '/api/collector/push-token';
for (const id of ['pk1', 'pk2']) {
  await seed(`INSERT INTO admin_users (id, username, password, name, role, isActive, createdAt, updatedAt)
    VALUES ('${id}', '${id}', 'x', 'Kolektor ${id}', 'COLLECTOR', 1, '${old}', '${old}')`);
}
const row = (id, collector, token) => seed(`INSERT INTO collector_push_tokens (id, collectorId, token, platform, createdAt, lastUsedAt)
  VALUES ('${id}', '${collector}', '${token}', 'android', '${old}', '${old}')`);
await row('pkt_move', 'pk2', 'fcm-pindah');
await row('pkt_same', 'pk1', 'fcm-lama');
await row('pkt_other', 'pk2', 'fcm-milik-pk2');
await row('pkt_keep', 'pk2', 'fcm-tetap');

const A = await as('pk1');
const B = await as('pk2');
const post = (body, note, expect, cookie = A) => ({ method: 'POST', path: PATH, cookie, body, note, expect });
const del = (query, note, expect, cookie = A) => ({ method: 'DELETE', path: `${PATH}${query}`, cookie, note, expect });
const denied = { status: 401, success: false, error: 'Unauthorized' };
const ok = { status: 200, success: true };
const required = { status: 400, success: false, error: 'token is required' };
const broken = { status: 500, success: false, error: 'Internal server error' };
const TABLES = ['collector_push_tokens'];

await scenario('push-token: daftar', [
  post({ token: 'fcm-x' }, 'tanpa cookie', denied, ''),
  post({ token: 'fcm-x' }, 'token rusak', denied, 'collector-token=abc.def.ghi'),
  post({ token: 'fcm-x' }, 'cookie admin', denied, `next-auth.session-token=${fixtures.tokens.admin.super}`),
  post({ token: 'fcm-x' }, 'kolektor yang kini finance', denied, `collector-token=${fixtures.tokens.collectorRoleChanged}`),
  del('?token=fcm-tetap', 'hapus tanpa cookie', denied, ''),
  post('{', 'JSON rusak', broken),
  post('null', 'null', broken),
  post({}, 'kosong', required),
  post('[1]', 'larik', required),
  post({ token: '' }, 'token kosong', required),
  post({ token: 5 }, 'token angka', required),
  post({ token: ['x'] }, 'token larik', required),
  post({ token: '   ' }, 'token spasi', broken),
  post({ token: 'fcm-p1', platform: 5 }, 'platform angka', broken),
  post({ token: 'fcm-p2', platform: {} }, 'platform objek', broken),
  post({ token: 'x'.repeat(501) }, 'token terlalu panjang'),
  post({ token: 'fcm-p3', platform: 'p'.repeat(192) }, 'platform terlalu panjang'),
  post({ token: 'fcm-baru' }, 'baru, platform bawaan', ok),
  post({ token: '  fcm-rapi  ', platform: 'ios' }, 'spasi dibuang, ios', ok),
  post({ token: 'fcm-nol', platform: 0 }, 'platform 0 jadi android', ok),
  post({ token: 'fcm-kosong', platform: '' }, 'platform kosong jadi android', ok),
  post({ token: 'fcm-lama', platform: 'ios' }, 'token sendiri diperbarui', ok),
  post({ token: 'fcm-pindah' }, 'token pindah dari kolektor lain', ok),
  post({ token: 'FCM-BARU', platform: 'ios' }, 'beda huruf besar: ikut aturan kolasi', ok),
  post({ token: 'x'.repeat(500) }, 'token 500 karakter', ok),
]);
await compareTables(TABLES);
await compareTimes('collector_push_tokens', 'token', ['lastUsedAt', 'createdAt']);

await scenario('push-token: hapus', [
  del('?token=fcm-milik-pk2', 'milik kolektor lain: tidak terhapus', { ...ok, removed: 0 }),
  del('?token=tidak-ada', 'tidak ada', { ...ok, removed: 0 }),
  del('?token=%20fcm-rapi%20', 'dengan spasi', { ...ok, removed: 1 }),
  del('?token=fcm-nol&token=fcm-kosong', 'dua nilai: yang pertama', { ...ok, removed: 1 }),
  del('?token=fcm-lama', 'satu token', { ...ok, removed: 1 }),
  del('?token=fcm-lama', 'lagi', { ...ok, removed: 0 }),
  del('?token=', 'token kosong: semua milik kolektor ini', ok),
  del('', 'tanpa token, sudah kosong', { ...ok, removed: 0 }),
  del('?token=%20', 'pk2, token spasi: semua', ok, B),
]);
await compareTables(TABLES);
await finish();
