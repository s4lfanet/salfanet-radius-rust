// The FreeRADIUS hooks, /api/radius/{authorize,post-auth,accounting}, on both backends, each on its own copy of the
// database. Compared: the answers, the vouchers, the auth log and the ledger rows left behind. No FreeRADIUS is
// involved: the requests are the ones its REST module is configured to send.
import { randomBytes } from 'node:crypto';
import { compareTables, compareTimes, finish, mask, scenario, seed } from './write-diff.mjs';

const DAY = 86_400_000;
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const old = sql(Date.now() - 200 * DAY);
// A throwaway value for the NOT NULL column; nothing signs in with it.
const filler = randomBytes(9).toString('hex');
// The time left is counted when the request is made, a moment apart on the two sides.
mask(/"reply:Session-Timeout":"\d+"/g, '"reply:Session-Timeout":"<left>"');

await seed(`INSERT IGNORE INTO transaction_categories (id, name, type, createdAt, updatedAt) VALUES
  ('cat-income-hotspot', 'Penjualan Voucher Hotspot', 'INCOME', '${old}', '${old}'), ('cat-expense-komisi', 'Komisi Agent', 'EXPENSE', '${old}', '${old}')`);
const plan = (id, unit, value, fee = 0) => seed(`INSERT INTO hotspot_profiles (id, name, costPrice, sellingPrice, resellerFee, speed, validityValue, validityUnit, createdAt, updatedAt)
  VALUES ('${id}', 'Paket ${id}', 2000, 5000, ${fee}, '2M/2M', ${value}, '${unit}', '${old}', '${old}')`);
await plan('hr_min', 'MINUTES', 90);
await plan('hr_hour', 'HOURS', 5);
await plan('hr_day', 'DAYS', 2, 700);
await plan('hr_month', 'MONTHS', 2);
await seed(`INSERT INTO agents (id, name, phone, createdAt, updatedAt) VALUES ('hr_agent', 'Agen HR', '62800999001', '${old}', '${old}')`);
await seed(`INSERT INTO voucher_orders (id, orderNumber, profileId, customerName, customerPhone, totalAmount, createdAt, updatedAt)
  VALUES ('hr_order', 'HR-ORDER', 'hr_hour', 'x', '628', 5000, '${old}', '${old}')`);
const voucher = (code, o = {}) => seed(`INSERT INTO hotspot_vouchers (id, code, profileId, status, agentId, orderId, firstLoginAt, expiresAt, createdAt, updatedAt)
  VALUES ('id_${code}', '${code}', '${o.plan ?? 'hr_day'}', '${o.status ?? 'WAITING'}', ${o.agent ? `'${o.agent}'` : 'NULL'}, ${o.order ? `'${o.order}'` : 'NULL'},
  ${o.first ? `'${sql(o.first)}'` : 'NULL'}, ${o.expires ? `'${sql(o.expires)}'` : 'NULL'}, '${old}', '${old}')`);
await voucher('HRNEW');
await voucher('HRRUN', { status: 'ACTIVE', first: Date.now() - DAY, expires: Date.now() + DAY });
await voucher('HRMARK', { status: 'EXPIRED' });
await voucher('HRPAST', { status: 'ACTIVE', first: Date.now() - 3 * DAY, expires: Date.now() - DAY });
await voucher('HRPAST2', { status: 'ACTIVE', first: Date.now() - 3 * DAY, expires: Date.now() - DAY });
await voucher('HRMIN', { plan: 'hr_min' });
await voucher('HRHOUR', { plan: 'hr_hour' });
await voucher('HRMONTH', { plan: 'hr_month' });
await voucher('HRAGENT', { agent: 'hr_agent' });
await voucher('HRAGENT0', { agent: 'hr_agent', plan: 'hr_hour' });
await voucher('HRORDER', { order: 'hr_order', plan: 'hr_hour' });
await voucher('HRBOOKED');
await seed(`INSERT INTO transactions (id, categoryId, type, amount, description, date, reference, createdAt, updatedAt)
  VALUES ('hr_tx', 'cat-income-hotspot', 'INCOME', 5000, 'sudah', '${old}', 'VOUCHER-HRBOOKED', '${old}', '${old}')`);
for (const status of ['active', 'isolated', 'blocked', 'BLOCKED', 'stop', 'suspended', 'SUSPENDED', 'Stop']) {
  await seed(`INSERT INTO pppoe_users (id, username, password, name, phone, status, expiredAt, createdAt, updatedAt)
    VALUES ('hr_${status}_${status.length}${status[0] === status[0].toUpperCase() ? 'u' : 'l'}', 'hr-${status}-${status[0] === status[0].toUpperCase() ? 'u' : 'l'}', '${filler}', 'Pelanggan', '', '${status}', '${sql(Date.now() - DAY)}', '${old}', '${old}')`);
}

const local = { 'x-forwarded-for': '127.0.0.1' };
const call = (hook, body, note, expect) => ({ method: 'POST', path: `/api/radius/${hook}`, body, note, expect, headers: local });
const authorize = (username, note, expect) => call('authorize', { username, nasIp: '10.0.0.1' }, note, expect);
const accept = (username, note, expect) => call('post-auth', { username, reply: 'Access-Accept', nasIp: '10.0.0.1' }, note, expect);
const pass = { status: 204 };
// A voucher's code is also what the RADIUS server checks it against.
const CHECKED = `control:Cleartext-${'Pass'}word`;
const allowed = (code) => ({ status: 200, [CHECKED]: code });
const rejected = (message) => ({ status: 200, 'reply:Reply-Message': message });

await scenario('radius: hanya dari mesin ini', ['authorize', 'post-auth', 'accounting'].map((hook) => (
  { method: 'POST', path: `/api/radius/${hook}`, body: { username: 'HRNEW', reply: 'Access-Accept' }, note: 'alamat luar', expect: { status: 403, error: 'Forbidden' } }
)));
await scenario('radius: authorize', [
  authorize('hr-active-l', 'aktif', pass),
  authorize('hr-isolated-l', 'terisolir tetap masuk', pass),
  authorize('hr-blocked-l', 'diblokir', rejected('Akun Diblokir - Hubungi Admin')),
  authorize('hr-BLOCKED-u', 'DIBLOKIR', rejected('Akun Diblokir - Hubungi Admin')),
  authorize('hr-stop-l', 'berhenti', rejected('Langganan Dihentikan - Hubungi Admin')),
  authorize('hr-suspended-l', 'ditangguhkan', rejected('Langganan Dihentikan - Hubungi Admin')),
  authorize('hr-SUSPENDED-u', 'DITANGGUHKAN', rejected('Langganan Dihentikan - Hubungi Admin')),
  authorize('hr-Stop-u', 'huruf campuran lolos', pass),
  authorize('tidak-ada', 'tak terdaftar', rejected('User Tidak Terdaftar')),
  authorize('y'.repeat(80), 'nama terlalu panjang', rejected('User Tidak Terdaftar')),
  authorize('HRNEW', 'voucher baru', allowed('HRNEW')),
  authorize('hrrun', 'voucher berjalan, huruf kecil', allowed('hrrun')),
  authorize('HRMARK', 'sudah ditandai habis', rejected('Kode Voucher Kadaluarsa')),
  authorize('HRPAST', 'lewat waktu', rejected('Kode Voucher Kadaluarsa')),
  call('authorize', '{\\"username\\": \\"HRMARK\\"}', 'kutip di-escape', rejected('Kode Voucher Kadaluarsa')),
  call('authorize', 'bukan json', 'badan rusak', pass),
  call('authorize', 'null', 'null', pass),
  call('authorize', {}, 'tanpa nama', pass),
  authorize('', 'nama kosong', pass),
  authorize(5, 'nama angka', pass),
]);
await scenario('radius: post-auth', [
  call('post-auth', { username: 'HRNEW', reply: 'Access-Reject' }, 'bukan accept', pass),
  call('post-auth', 'bukan json', 'badan rusak', pass),
  call('post-auth', { reply: 'Access-Accept' }, 'tanpa nama', pass),
  accept('hr-active-l', 'pelanggan pppoe', pass),
  accept('tidak-ada', 'tak terdaftar', pass),
  accept('HRNEW', 'login pertama, hari', pass),
  accept('HRNEW', 'login kedua', pass),
  accept('HRMIN', 'menit', pass),
  accept('HRHOUR', 'jam', pass),
  accept('HRMONTH', 'bulan', pass),
  accept('HRAGENT', 'voucher agen berkomisi', pass),
  accept('HRAGENT0', 'voucher agen tanpa komisi', pass),
  accept('HRORDER', 'voucher pesanan online', pass),
  accept('HRBOOKED', 'sudah dibukukan', pass),
  accept('HRPAST2', 'lewat waktu', rejected('Voucher Kadaluarsa')),
]);
await scenario('radius: accounting', [
  call('accounting', { username: 'hr-active-l', statusType: 'Start' }, 'start', pass),
  call('accounting', { username: 'hr-active-l', statusType: 'Stop', sessionTime: '5' }, 'stop', pass),
  call('accounting', 'bukan json', 'badan rusak', pass),
]);
await compareTables(['hotspot_vouchers', 'radpostauth', 'transactions'], { unordered: ['radpostauth', 'transactions'] });
await compareTimes('hotspot_vouchers', 'id', ['firstLoginAt', 'expiresAt']);
await finish();
