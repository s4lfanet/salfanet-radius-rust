// Customer sign-in on both backends, each on its own copy of the database: /api/customer/login, /api/customer/auth/*
// and /api/customer/me. OTP messages go to a stand-in gateway on this machine; no real one is contacted.
// Compared: the responses, the messages, and the session, history and activity rows left behind.
// The last part shows the one deliberate difference: text without a digit must not open an account.
import { createServer } from 'node:http';
import { bases, check, compareTables, compareTimes, finish, mask, remember, scenario, seed, weak } from './write-diff.mjs';

mask(/^[\w-]{64}$/, '<session>');
mask(/^\d{6}$/, '<otp>');
mask(/(?<=kode )\d{6}/gi, '<otp>');
mask(/(?<=OTP Anda: )\d{6}/g, '<otp>');

let answer = 200;
const calls = { legacy: [], rust: [] };
const gate = createServer((req, res) => {
  let body = '';
  req.on('data', (chunk) => { body += chunk; });
  req.on('end', () => {
    calls[req.headers['user-agent'] === 'salfanet-radius' ? 'rust' : 'legacy'].push(JSON.parse(body));
    res.writeHead(answer, { 'content-type': 'application/json' });
    res.end('{"status":true}');
  });
});
await new Promise((done) => gate.listen(3201, '127.0.0.1', done));
const gateway = (label, count) => {
  if (calls.legacy.length !== count) weak(`${label}: legacy sent ${calls.legacy.length} messages, expected ${count}`);
  check(`${label}: ${count} messages`, calls.legacy, calls.rust);
  calls.legacy.length = 0;
  calls.rust.length = 0;
};

const DAY = 86_400_000;
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const old = sql(Date.now() - 200 * DAY);
const later = sql(Date.now() + DAY);
const lit = (v) => (v === null || v === undefined ? 'NULL' : `'${v}'`);
await seed(`DELETE FROM whatsapp_providers`);
await seed(`DELETE FROM whatsapp_templates WHERE type = 'otp-login'`);
await seed(`DELETE FROM whatsapp_reminder_settings`);
await seed(`UPDATE companies SET name = ' ISP Uji '`);
await seed(`UPDATE pppoe_users SET phone = CONCAT('x', id) WHERE phone = ''`);
await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('ca_plan', 'Paket CA', 175000, '${old}', '${old}', 20, 10, 'grp_ca', 'MONTHS', 1)`);
const customer = (id, phone, o = {}) => seed(`INSERT INTO pppoe_users (id, username, password, name, phone, email, address, latitude, longitude, customer_id, status, profileId, expiredAt, balance, autoRenewal, subscriptionType, createdAt, updatedAt)
  VALUES ('${id}', 'u-${id}', 'pw', '${o.name ?? `Pelanggan ${id}`}', '${phone}', ${lit(o.email)}, ${lit(o.address)}, ${o.lat ?? 'NULL'}, ${o.lng ?? 'NULL'}, ${lit(o.cid)}, '${o.status ?? 'active'}', ${lit(o.plan)}, ${lit(o.expires)}, ${o.balance ?? 0}, ${o.auto ?? 0}, '${o.type ?? 'POSTPAID'}', '${old}', '${old}')`);
await customer('ca_1', '6289911110001', { cid: '90000001', plan: 'ca_plan', email: 'a@example.invalid', address: 'Jl. Mawar', lat: -6.25, lng: 106, expires: later, balance: 5000, auto: 1, type: 'PREPAID' });
await customer('ca_2', '089911110002');
await customer('ca_3', '0899-1111-0003', { cid: 'ABC123', name: '' });
await customer('ca_4', '6289911110004', { status: 'blocked', cid: '90000004' });
await customer('ca_5', '6289911110005');
await customer('ca_6', '6289911110006');
await customer('ca_7', '6289911110007');
await customer('ca_8', '6289911110008');
const session = (id, user, o) => seed(`INSERT INTO customer_sessions (id, userId, phone, otpCode, otpExpiry, token, expiresAt, verified, createdAt, updatedAt)
  VALUES ('ca_s_${id}', '${user}', '${o.phone ?? '6289900000000'}', ${lit(o.code)}, ${lit(o.until)}, ${lit(o.token)}, ${lit(o.expires)}, ${o.verified ?? 0}, '${o.created ?? old}', '${old}')`);
const settings = async (on, minutes = 5) => {
  await seed(`DELETE FROM whatsapp_reminder_settings`);
  if (on !== null) await seed(`INSERT INTO whatsapp_reminder_settings (id, enabled, reminderDays, otpEnabled, otpExpiry, createdAt, updatedAt) VALUES ('ca_set', 1, '[]', ${on}, ${minutes}, '${old}', '${old}')`);
};

// Every request comes from its own address, so the limits do not mix.
let host = 0;
const fresh = () => { host++; return { 'x-forwarded-for': `198.51.${100 + Math.floor(host / 250)}.${(host % 250) + 1}` }; };
const post = (path, body, note, expect, extra = {}) => ({ method: 'POST', path: `/api/customer/${path}`, body, note, expect, headers: fresh(), future: ['expiresAt', 'expiredAt'], ...extra });
const me = (authorization, note, expect) => ({ method: 'GET', path: '/api/customer/me', authorization, note, expect, future: ['expiredAt'] });
const st = (status, more = {}) => ({ status, ...more });
const TABLES = ['customer_sessions', 'whatsapp_history', 'activity_logs'];
const engine = { statusOnly: true };

await settings(0);
await scenario('login', [
  post('auth/login', '{', 'JSON rusak', st(400, { error: 'Invalid JSON body' })),
  ...['null', '[1]', '5', '"x"', '{}'].map((b) => post('auth/login', b, b, st(422, { error: 'Validation failed' }))),
  post('auth/login', { phone: '', identifier: '' }, 'kosong', st(422)),
  ...[5, null, true, ['x'], { a: 1 }].map((v) => post('auth/login', { phone: v, identifier: 'x' }, `nomor ${JSON.stringify(v)}`, st(422))),
  post('auth/login', { phone: 5, identifier: 5 }, 'keduanya salah', st(422)),
  post('auth/login', { phone: '1'.repeat(21) }, 'nomor terlalu panjang', st(422)),
  post('auth/login', { identifier: 'x'.repeat(51) }, 'id terlalu panjang', st(422)),
  post('auth/login', { phone: '6289999999999' }, 'tidak terdaftar', st(404, { error: 'Phone number or customer ID not registered' })),
  post('auth/login', { phone: '6289911110001' }, 'nomor 62', st(200, { otpEnabled: false, 'user.id': 'ca_1' }), { save: { tok1: 'token' } }),
  post('auth/login', { phone: '0899-1111-0001' }, 'nomor 08 dengan garis', st(200, { 'user.id': 'ca_1' })),
  post('auth/login', { phone: '89911110002' }, 'tanpa awalan, tersimpan 08', st(200, { 'user.id': 'ca_2' })),
  post('auth/login', { identifier: '90000001' }, 'id pelanggan', st(200, { 'user.id': 'ca_1' })),
  post('auth/login', { identifier: 'abc123' }, 'id pelanggan huruf', st(200, { 'user.id': 'ca_3' })),
  post('auth/login', { phone: '0899-1111-0003' }, 'nomor tersimpan apa adanya', st(200, { 'user.id': 'ca_3' })),
  post('auth/login', { phone: '6289911110002', identifier: '90000001' }, 'id didahulukan', st(200, { 'user.id': 'ca_1' })),
  post('auth/login', { phone: '6289911110004' }, 'diblokir: tetap masuk', st(200, { 'user.status': 'blocked' })),
]);
await scenario('login aplikasi lama', [
  post('login', '{', 'JSON rusak', st(500, { message: 'Terjadi kesalahan saat login' })), post('login', 'null', 'null', st(500)),
  post('login', {}, 'kosong', st(400, { message: 'Nomor HP atau Customer ID harus diisi' })),
  post('login', { identifier: 5 }, 'angka', st(500)),
  post('login', { identifier: '62111' }, 'tidak terdaftar', st(404)),
  post('login', { identifier: '90000004' }, 'diblokir', st(403)),
  post('login', { identifier: '90000001' }, 'berhasil, sesi lama dihapus', st(200, { 'user.balance': 5000 }), { save: { tok2: 'token' } }),
  post('login', { identifier: 'ABC123' }, 'data minim', st(200, { 'user.name': 'u-ca_3', 'user.profileName': 'Unknown' })),
]);
await scenario('login tanpa OTP', [
  post('auth/bypass-login', '{', 'JSON rusak', st(500), engine), post('auth/bypass-login', {}, 'kosong', st(400, { error: 'Phone number is required' })),
  post('auth/bypass-login', { phone: 5 }, 'angka', st(500), engine),
  post('auth/bypass-login', { phone: '90000001' }, 'id pelanggan tidak diterima', st(404, { error: 'Phone number not registered' })),
  post('auth/bypass-login', { phone: '089911110001' }, 'berhasil', st(200, { 'user.subscriptionType': 'PREPAID' })),
  post('auth/bypass-login', { phone: '089911110002' }, 'alamat dari x-real-ip', st(200), { headers: { 'x-forwarded-for': '', 'x-real-ip': '198.51.99.1' } }),
]);
await session('basi', 'ca_1', { token: 'casesi-basi', expires: old, verified: 1 });
await session('belum', 'ca_1', { token: 'casesi-belum', expires: later });
await session('hantu', 'ca_hilang', { token: 'casesi-hantu', expires: later, verified: 1 });
await session('dua', 'ca_2', { token: 'casesi-dua', expires: later, verified: 1 });
await scenario('profil dan keluar', [
  me('', 'tanpa token', st(401, { error: 'Unauthorized' })), me('Bearer salah', 'token salah', st(401, { error: 'Invalid or expired token' })),
  me('Bearer {{tok1}}', 'sesi yang dihapus login baru', st(401)), me('Bearer {{tok2}}', 'sesi baru', st(200, { 'user.longitude': 106, 'user.autoRenewal': true })),
  me('{{tok2}}', 'tanpa Bearer', st(200)), me('Bearer casesi-basi', 'kedaluwarsa', st(401)), me('Bearer casesi-belum', 'belum terverifikasi', st(401)),
  me('Bearer casesi-hantu', 'pelanggan dihapus', st(404, { error: 'User not found' })), me('Bearer casesi-dua', 'data minim', st(200, { 'user.profile': null })),
  post('auth/logout', undefined, 'tanpa token', st(200, { message: 'Logged out' })), post('auth/logout', undefined, 'tanpa Bearer: tidak keluar', st(200), { authorization: '{{tok2}}' }),
  me('Bearer {{tok2}}', 'masih masuk', st(200)), post('auth/logout', undefined, 'keluar', st(200), { authorization: 'Bearer {{tok2}}' }), me('Bearer {{tok2}}', 'sudah keluar', st(401)),
]);
await compareTables(TABLES, { unordered: ['customer_sessions'] });

await settings(1);
await scenario('OTP aktif', [
  post('auth/login', { phone: '089911110001' }, 'login meminta OTP', st(200, { requireOTP: true, token: null })),
  post('auth/login', { identifier: 'ABC123' }, 'nomor milik pelanggan', st(200, { 'user.phone': '0899-1111-0003' })),
  post('login', { identifier: '90000001' }, 'aplikasi lama ditolak', st(403, { requireOTP: true })),
  post('login', { identifier: '62111' }, 'aplikasi lama: tidak membocorkan nomor', st(403)),
  post('auth/bypass-login', { phone: '62111' }, 'bypass ditolak', st(403)),
]);

const provider = (url) => seed(`INSERT INTO whatsapp_providers (id, name, type, apiKey, apiUrl, isActive, priority, createdAt, updatedAt) VALUES ('ca_p', 'Uji', 'fonnte', 'k', '${url}', 1, 0, '${old}', '${old}')`);
await scenario('kirim OTP', [
  post('auth/send-otp', '{', 'JSON rusak', st(400)), post('auth/send-otp', 'null', 'null', st(422)), post('auth/send-otp', {}, 'kosong', st(422)),
  post('auth/send-otp', { phone: '0812' }, 'terlalu pendek', st(422)), post('auth/send-otp', { phone: '1'.repeat(21) }, 'terlalu panjang', st(422)),
  post('auth/send-otp', { phone: 628123456789 }, 'angka', st(422)), post('auth/send-otp', { phone: '6289999999999' }, 'tidak terdaftar', st(404)),
  post('auth/send-otp', { phone: 'abcdefgh' }, 'huruf', st(404)),
  post('auth/send-otp', { phone: '6289911110008' }, 'tanpa penyedia: kode dihapus', st(500, { error: 'Failed to send OTP. Please try again.' })),
]);
gateway('tanpa penyedia', 0);
await provider('http://127.0.0.1:3201/x');
await scenario('kirim OTP', [post('auth/send-otp', { phone: '0899-1111-0005' }, 'berhasil, kalimat bawaan', st(200, { expiresIn: 5 }))]);
gateway('OTP kalimat bawaan', 1);
await seed(`INSERT INTO whatsapp_templates (id, name, type, message, isActive, createdAt, updatedAt) VALUES ('ca_t', 'OTP', 'otp-login', '{{companyName}}: kode {{otpCode}}, {{expiryMinutes}} mnt', 1, '${old}', '${old}')`);
await settings(1, 10);
await remember('otp', `SELECT otpCode FROM customer_sessions WHERE phone = '6289911110005' AND otpCode IS NOT NULL`);
await scenario('kirim lalu pakai OTP', [
  post('auth/send-otp', { phone: '6289911110006' }, 'templat admin, 10 menit', st(200, { expiresIn: 10 })),
  post('auth/verify-otp', { phone: '6289911110006', otpCode: '{{otp}}' }, 'kode milik nomor lain', st(400, { error: 'Invalid OTP code' })),
  post('auth/verify-otp', { phone: '089911110005', otpCode: '{{otp}}' }, 'kode benar', st(200, { 'user.id': 'ca_5' }), { save: { tok5: 'token' } }),
  post('auth/verify-otp', { phone: '089911110005', otpCode: '{{otp}}' }, 'kode dipakai lagi', st(400, { error: 'Invalid OTP code' })),
  me('Bearer {{tok5}}', 'masuk dengan OTP', st(200, { 'user.id': 'ca_5' })),
  post('auth/send-otp', { phone: '6289911110006' }, 'kedua', st(200)), post('auth/send-otp', { phone: '6289911110006' }, 'ketiga', st(200)),
  post('auth/send-otp', { phone: '6289911110006' }, 'keempat ditolak', st(429)),
]);
gateway('OTP templat', 3);
answer = 500;
await scenario('kirim OTP', [post('auth/send-otp', { phone: '6289911110007' }, 'penyedia gagal: kode dihapus', st(500))]);
gateway('penyedia gagal', 1);
answer = 200;
await settings(null);
await scenario('kirim OTP', [post('auth/send-otp', { phone: '6289911110007' }, 'tanpa pengaturan: boleh', st(200, { expiresIn: 5 }))]);
gateway('tanpa pengaturan', 1);
await settings(0);
await scenario('kirim OTP', [post('auth/send-otp', { phone: '6289911110007' }, 'OTP dimatikan', st(403, { error: 'OTP login is currently disabled' }))]);

await session('v1', 'ca_1', { phone: '6289922220001', code: '4321', until: later });
await session('v2', 'ca_1', { phone: '6289922220002', code: '4321', until: old });
await session('v3', 'ca_1', { phone: '6289922220003', code: '4321' });
await session('v4', 'ca_1', { phone: '6289922220004', code: '4321', until: later, verified: 1 });
await session('v5a', 'ca_1', { phone: '6289922220005', code: '4321', until: later });
await session('v5b', 'ca_1', { phone: '6289922220005', code: '4321', until: old, created: sql(Date.now() - DAY) });
await session('v6', 'ca_hilang', { phone: '6289922220006', code: '4321', until: later });
const verify = (n, note, expect) => post('auth/verify-otp', { phone: `628992222000${n}`, otpCode: '4321' }, note, expect);
await scenario('periksa OTP', [
  post('auth/verify-otp', '{', 'JSON rusak', st(400)), post('auth/verify-otp', {}, 'kosong', st(422)), post('auth/verify-otp', '[]', 'larik', st(422)),
  post('auth/verify-otp', { phone: '1', otpCode: '1' }, 'keduanya pendek', st(422)), post('auth/verify-otp', { phone: '6289922220001', otpCode: 4321 }, 'kode angka', st(422)),
  post('auth/verify-otp', { phone: '6289922220001', otpCode: '1'.repeat(11) }, 'kode panjang', st(422)),
  verify(1, 'benar', st(200)), verify(2, 'kedaluwarsa', st(400, { error: 'OTP code has expired' })), verify(3, 'tanpa batas waktu', st(200)),
  verify(4, 'sudah terverifikasi', st(400, { error: 'Invalid OTP code' })), verify(5, 'yang terbaru kedaluwarsa', st(400, { error: 'OTP code has expired' })),
  verify(6, 'pelanggan dihapus', st(200, { user: null })),
]);
await compareTables(TABLES, { unordered: ['customer_sessions'] });
await compareTimes('customer_sessions', 'id', ['expiresAt', 'otpExpiry', 'updatedAt'], { where: "id LIKE 'ca\\_s\\_%'" });
await compareTimes('customer_sessions', 'phone', ['otpExpiry'], { where: "phone = '6289911110007'" });

// Ten tries in fifteen minutes, then no more, on every route that opens an account.
for (const [path, body] of [['auth/login', { phone: '62111' }], ['login', { identifier: '62111' }], ['auth/bypass-login', { phone: '62111' }], ['auth/verify-otp', { phone: '62111111', otpCode: '1111' }]]) {
  const headers = fresh();
  await scenario('batas percobaan', Array.from({ length: 11 }, (_, i) => post(path, body, `ke-${i + 1}`, st(i < 10 ? (path === 'auth/verify-otp' ? 400 : 404) : 429), { headers })));
}

// The deliberate difference, with the OTP off: fillers in the phone column are not phone numbers.
await customer('ca_kosong', '');
const FILLERS = [['auth/login', { identifier: 'abc' }, 'ca_kosong'], ['login', { identifier: 'abc' }, 'ca_kosong'], ['auth/bypass-login', { phone: 'abc' }, 'ca_kosong'], ['auth/login', { identifier: '   ' }, 'ca_kosong'], ['auth/login', { identifier: '0' }, 'ca_nol'], ['auth/bypass-login', { phone: '-' }, 'ca_strip']];
for (const [path, body, owner] of FILLERS) {
  if (owner !== 'ca_kosong') { await seed(`DELETE FROM pppoe_users WHERE id IN ('ca_kosong', 'ca_nol', 'ca_strip')`); await customer(owner, owner === 'ca_nol' ? '0' : '-'); }
  const send = async (base) => {
    const response = await fetch(`${base}/api/customer/${path}`, { method: 'POST', headers: { 'content-type': 'application/json', ...fresh() }, body: JSON.stringify(body) });
    return [response.status, (await response.json()).user?.id];
  };
  const [legacy, rust] = [await send(bases.legacy), await send(bases.rust)];
  if (legacy[0] !== 200 || legacy[1] !== owner) weak(`${path} ${JSON.stringify(body)}: legacy answered ${legacy}, expected to open ${owner}`);
  check(`beda sengaja, ${path} ${JSON.stringify(body)}: Node membuka ${owner} (${legacy[0]}), Rust menolak`, [404, undefined], rust);
}
gate.closeAllConnections();
gate.close();
await finish();
