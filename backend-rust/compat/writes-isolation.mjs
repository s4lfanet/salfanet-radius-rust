// `/api/settings/isolation`, its message templates and the POSTPAID isolation date mode on both backends, each on
// its own copy of the database. The legacy route also tries to route the pool through `ppp0`, which the machine
// running this does not have.
import { compareTables, compareTimes, finish, scenario, seed } from './write-diff.mjs';

const URL = '/api/settings/isolation';
const TEMPLATES = `${URL}/templates`;
const MODE = `${URL}/postpaid-mode`;
// Later steps share the legacy database, so everything touched is put back at the end.
for (const table of ['companies', 'radgroupreply', 'isolation_templates', 'pppoe_users']) {
  await seed(`DROP TABLE IF EXISTS iso_kept_${table}`);
  await seed(`CREATE TABLE iso_kept_${table} AS SELECT * FROM ${table}`);
}
await seed(`UPDATE companies SET timezone = 'Asia/Jakarta'`);
await seed('DELETE FROM isolation_templates');
await seed(`UPDATE pppoe_users SET subscriptionType = 'POSTPAID', billingDay = 15, postpaidIsolirMode = 'PAYMENT_DATE' ORDER BY id LIMIT 4`);
await seed('UPDATE pppoe_users SET billingDay = 31 ORDER BY id LIMIT 1');
await seed(`UPDATE pppoe_users SET subscriptionType = 'POSTPAID', billingDay = NULL ORDER BY id DESC LIMIT 1`);

const step = (method, path, note, { body, status = 200, actor = 'super', ...rest } = {}) => ({ method, path, actor, note, body, expect: { status }, ...rest });
const put = (body, note, status = 200) => step('PUT', URL, note, { body, status, drop: ['qrisDeviceKey', 'qrisDeviceSecret'] });

await scenario('izin', [
  step('GET', URL, 'tanpa sesi', { actor: null, status: 401 }),
  step('PUT', URL, 'tanpa izin', { actor: 'viewer', status: 403, body: {} }),
  step('GET', TEMPLATES, 'tanpa izin', { actor: 'viewer', status: 403 }),
  step('POST', MODE, 'tanpa izin', { actor: 'viewer', status: 403, body: { mode: 'DUE_DATE' } }),
]);

await scenario('pengaturan', [
  step('GET', URL, 'awal'),
  put({
    isolationEnabled: true, isolationIpPool: '192.168.222.0/24', isolationServerIp: '203.0.113.5', isolationRateLimit: '128k/1M',
    isolationRedirectUrl: 'https://isp.example.test/isolated', isolationMessage: 'Tagihan belum dibayar', isolationAllowDns: false,
    isolationAllowPayment: true, isolationNotifyWhatsapp: false, isolationNotifyEmail: true, gracePeriodDays: 3, postpaidIsolirMode: 'PAYMENT_DATE',
  }, 'semua'),
  step('GET', URL, 'setelah semua'),
  put({ isolationServerIp: '', postpaidIsolirMode: 'lain' }, 'ip dikosongkan, mode tak dikenal'),
  put({}, 'kosong'),
  put({ isolationIpPool: '10.0.0.0' }, 'pool salah', 400),
  put({ isolationServerIp: 'billing.example' }, 'ip salah', 400),
  put({ isolationRateLimit: 'cepat' }, 'batas salah', 400),
  put({ gracePeriodDays: 31 }, 'masa tenggang salah', 400),
  step('GET', URL, 'akhir'),
]);
await compareTables(['companies']);
await compareTables(['radgroupreply'], { unordered: ['radgroupreply'] });

const full = { type: 'whatsapp', name: 'WA uji', subject: null, message: 'Halo {{customerName}}', variables: { customerName: 'Nama' } };
await scenario('templat', [
  step('GET', TEMPLATES, 'kosong'),
  step('POST', TEMPLATES, 'halaman', { body: { ...full, type: 'html_page', name: 'Halaman uji', isActive: false }, save: { page: 'data.id' } }),
  step('POST', TEMPLATES, 'wa', { body: full, save: { wa: 'data.id' } }),
  step('POST', TEMPLATES, 'email', { body: { ...full, type: 'email', name: 'Email uji', subject: 'Isolir', variables: ['a'] }, save: { mail: 'data.id' } }),
  step('POST', TEMPLATES, 'kurang isian', { body: { type: 'email' }, status: 400 }),
  step('POST', TEMPLATES, 'jenis salah', { body: { ...full, type: 'sms' }, status: 500 }),
  step('GET', TEMPLATES, 'urut jenis'),
  step('GET', `${TEMPLATES}/{{wa}}`, 'satu'),
  step('PUT', `${TEMPLATES}/{{wa}}`, 'ubah', { body: { name: 'WA baru', subject: 'x', message: '', isActive: false } }),
  step('PUT', `${TEMPLATES}/{{mail}}`, 'subjek dikosongkan', { body: { subject: null, variables: { b: 1 } } }),
  step('PUT', `${TEMPLATES}/{{page}}`, 'tanpa isian', { body: {} }),
  step('PUT', `${TEMPLATES}/tidak-ada`, 'tidak ada', { body: { name: 'x' }, status: 500 }),
  step('DELETE', `${TEMPLATES}/{{page}}`, 'hapus'),
  step('DELETE', `${TEMPLATES}/{{page}}`, 'hapus lagi', { status: 500 }),
  step('GET', `${TEMPLATES}/{{page}}`, 'sudah dihapus', { status: 404 }),
  step('GET', TEMPLATES, 'akhir'),
]);
await compareTables(['isolation_templates']);

const mode = (value, note, status = 200) => step('POST', MODE, note, { body: { mode: value }, status });
await scenario('tanggal isolir', [
  step('GET', MODE, 'awal'),
  mode('lain', 'tidak dikenal', 400),
  mode('DUE_DATE', 'jatuh tempo'),
  step('GET', MODE, 'setelah jatuh tempo'),
]);
await compareTables(['pppoe_users']);
await compareTimes('pppoe_users', 'id', ['expiredAt']);
await scenario('tanggal bayar', [mode('PAYMENT_DATE', 'tanggal bayar'), step('GET', MODE, 'setelah tanggal bayar')]);
await compareTables(['pppoe_users']);

for (const table of ['radgroupreply', 'isolation_templates', 'companies']) {
  await seed(`DELETE FROM ${table}`);
  await seed(`INSERT INTO ${table} SELECT * FROM iso_kept_${table}`);
}
await seed(`UPDATE pppoe_users u JOIN iso_kept_pppoe_users k ON k.id = u.id SET u.subscriptionType = k.subscriptionType,
  u.billingDay = k.billingDay, u.postpaidIsolirMode = k.postpaidIsolirMode, u.expiredAt = k.expiredAt, u.updatedAt = k.updatedAt`);
for (const table of ['companies', 'radgroupreply', 'isolation_templates', 'pppoe_users']) await seed(`DROP TABLE iso_kept_${table}`);
await finish();
