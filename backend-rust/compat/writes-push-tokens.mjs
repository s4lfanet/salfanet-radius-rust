// POST and DELETE /api/{admin,agent,customer,technician}/push-token on both backends, each on its own copy of the
// database (the collector route has its own script). Compared: the responses and the token rows left behind.
// Only the storage is compared: Rust sends no FCM.
import { readFileSync } from 'node:fs';
import { SignJWT } from 'jose';
import { compareTables, compareTimes, finish, scenario, seed } from './write-diff.mjs';

const { tokens, secrets } = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const old = new Date(Date.now() - 200 * 86_400_000).toISOString().replace('T', ' ').slice(0, 23);
const later = new Date(Date.now() + 86_400_000).toISOString().replace('T', ' ').slice(0, 23);
const hs256 = (payload, secret) => new SignJWT(payload).setProtectedHeader({ alg: 'HS256' }).setIssuedAt().setExpirationTime('1h').sign(new TextEncoder().encode(secret));

for (const id of ['pt_c1', 'pt_c2']) {
  await seed(`INSERT INTO pppoe_users (id, username, password, name, phone, status, createdAt, updatedAt) VALUES ('${id}', 'u-${id}', 'pw', 'Pelanggan', '', 'active', '${old}', '${old}')`);
}
const session = (id, user, verified, expires) => seed(`INSERT INTO customer_sessions (id, userId, phone, token, verified, expiresAt, createdAt, updatedAt)
  VALUES ('pt_s_${id}', '${user}', '0812', 'sesi-${id}', ${verified}, ${expires ? `'${expires}'` : 'NULL'}, '${old}', '${old}')`);
await session('a', 'pt_c1', 1, later);
await session('b', 'pt_c2', 1, later);
await session('basi', 'pt_c1', 1, old);
await session('belum', 'pt_c1', 0, later);
await session('tanpa-batas', 'pt_c1', 1, null);
await session('hantu', 'pt_tidak_ada', 1, later);

const cookie = (name, token) => ({ cookie: `${name}=${token}` });
const bearer = (token) => ({ authorization: `Bearer ${token}` });
const unauthorized = { status: 401, success: false, error: 'Unauthorized' };
const required = { status: 401, error: 'Authorization header required' };
const invalid = { status: 401, error: 'Invalid or expired token' };
const NEXT = 'next-auth.session-token';
const APPS = {
  admin: {
    table: 'admin_push_tokens', owner: 'adminId', me: 'finance', other: 'super',
    auth: cookie(NEXT, tokens.admin.finance), rival: cookie(NEXT, tokens.admin.super),
    denied: [
      ['tanpa cookie', {}, unauthorized], ['akun nonaktif', cookie(NEXT, tokens.admin.disabled), unauthorized],
      ['akun hilang', cookie(NEXT, tokens.admin.ghost), unauthorized], ['kedaluwarsa', cookie(NEXT, tokens.adminExpired), unauthorized],
      ['rahasia salah', cookie(NEXT, tokens.adminWrongSecret), unauthorized],
    ],
  },
  agent: {
    table: 'agent_push_tokens', owner: 'agentId', me: 'agent', other: 'agent_off',
    auth: bearer(tokens.agent), rival: null,
    denied: [
      ['tanpa header', {}, required], ['tanpa Bearer', { authorization: tokens.agent }, required],
      ['bearer huruf kecil', { authorization: `bearer ${tokens.agent}` }, required],
      ['token rusak', bearer('abc.def.ghi'), invalid], ['sesi dicabut', bearer(tokens.agentRevoked), invalid],
      ['agen nonaktif', bearer(tokens.agentDisabled), invalid],
      ['agen tidak ada', bearer(await hs256({ agentId: 'tidak_ada', phone: '1', sessionVersion: 0 }, secrets.agent)), invalid],
    ],
  },
  customer: {
    table: 'customer_push_tokens', owner: 'userId', me: 'pt_c1', other: 'pt_c2',
    auth: bearer('sesi-a'), rival: bearer('sesi-b'), quotesErrors: true, blank: 'Invalid FCM token',
    denied: [
      ['tanpa header', {}, unauthorized], ['token asing', bearer('lain'), unauthorized], ['kedaluwarsa', bearer('sesi-basi'), unauthorized],
      ['belum terverifikasi', bearer('sesi-belum'), unauthorized], ['tanpa batas waktu', bearer('sesi-tanpa-batas'), unauthorized],
      ['bearer huruf kecil', { authorization: 'bearer sesi-a' }, unauthorized],
    ],
    extra: [
      ['token tanpa Bearer diterima', { authorization: 'sesi-a' }, { token: 'fcm-polos' }, { status: 200, success: true }],
      ['pelanggan sudah dihapus', bearer('sesi-hantu'), { token: 'fcm-hantu' }, { status: 500, success: false }, { statusOnly: true }],
    ],
  },
  technician: {
    table: 'technician_push_tokens', owner: 'technicianId', me: 'tech', other: 'legacy_tech',
    auth: cookie('technician-token', tokens.technician), rival: cookie('technician-token', tokens.technicianLegacy),
    denied: [
      ['tanpa cookie', {}, unauthorized], ['token rusak', cookie('technician-token', 'abc.def.ghi'), unauthorized],
      ['nonaktif', cookie('technician-token', tokens.technicianDisabled), unauthorized],
      ['kedaluwarsa', cookie('technician-token', tokens.technicianExpired), unauthorized],
      ['kolektor', cookie('technician-token', tokens.collector), unauthorized],
    ],
  },
};

for (const [app, a] of Object.entries(APPS)) {
  const PATH = `/api/${app}/push-token`;
  const row = (id, owner, token) => seed(`INSERT INTO ${a.table} (id, ${a.owner}, token, platform, createdAt, lastUsedAt) VALUES ('pt_${app}_${id}', '${owner}', '${token}', 'android', '${old}', '${old}')`);
  await row('move', a.other, 'fcm-pindah');
  await row('same', a.me, 'fcm-lama');
  await row('keep', a.other, 'fcm-tetap');
  const post = (body, note, expect, auth = a.auth, extra = {}) => ({ method: 'POST', path: PATH, body, note, expect, ...auth, ...extra });
  const del = (query, note, expect, auth = a.auth) => ({ method: 'DELETE', path: `${PATH}${query}`, note, expect, ...auth });
  const ok = { status: 200, success: true };
  const need = { status: 400, success: false, error: 'token is required' };
  // The customer route quotes the engine's own error text; only the status is compared there.
  const broken = (body, note) => (a.quotesErrors
    ? post(body, note, { status: 500, success: false }, a.auth, { statusOnly: true })
    : post(body, note, { status: 500, success: false, error: 'Internal server error' }));

  await scenario(`push-token ${app}: masuk`, a.denied.flatMap(([note, auth, expect]) => [
    post({ token: 'fcm-x' }, note, expect, auth), del('?token=fcm-tetap', `hapus, ${note}`, expect, auth),
  ]));
  await scenario(`push-token ${app}: daftar`, [
    broken('{', 'JSON rusak'), broken('null', 'null'),
    post({}, 'kosong', need), post('[1]', 'larik', need), post({ token: 5 }, 'token angka', need),
    post({ token: ' \t' }, 'token spasi', { status: 500, success: false, error: a.blank ?? 'Internal server error' }),
    broken({ token: 'fcm-p', platform: 5 }, 'platform angka'), broken({ token: 'x'.repeat(501) }, 'token terlalu panjang'),
    post({ token: '  fcm-baru ' }, 'baru, platform bawaan', ok),
    post({ token: 'fcm-ios', platform: 'ios' }, 'ios', ok),
    post({ token: 'fcm-lama', platform: 'ios' }, 'diperbarui', ok),
    post({ token: 'fcm-pindah' }, 'pindah pemilik', ok),
    ...(a.extra ?? []).map(([note, auth, body, expect, more]) => post(body, note, expect, auth, more)),
  ]);
  await compareTables([a.table]);
  await compareTimes(a.table, 'token', ['lastUsedAt', 'createdAt']);
  await scenario(`push-token ${app}: hapus`, [
    del('?token=fcm-tetap', 'milik orang lain', { ...ok, removed: 0 }),
    del('?token=%20fcm-ios%20', 'satu token, dengan spasi', { ...ok, removed: 1 }),
    del('?token=', 'semua', ok),
    del('', 'sudah kosong', { ...ok, removed: 0 }),
  ]);
  await compareTables([a.table]);
  if (a.rival) await scenario(`push-token ${app}: hapus`, [del('', 'pemilik lain, satu tersisa', { ...ok, removed: 1 }, a.rival)]);
}
await finish();
