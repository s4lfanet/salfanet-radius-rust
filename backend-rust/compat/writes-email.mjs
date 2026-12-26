// `/api/settings/email`, its templates and `/api/email/history` on both backends, each on its own copy of the
// database. No message is sent: the test route is not part of this.
import { compareTables, finish, scenario, seed } from './write-diff.mjs';

const URL = '/api/settings/email';
const TEMPLATES = `${URL}/templates`;
const HISTORY = '/api/email/history';
// Later steps share the legacy database, so everything touched is put back at the end.
const TABLES = ['email_settings', 'email_templates', 'email_history'];
for (const table of TABLES) {
  await seed(`DROP TABLE IF EXISTS em_kept_${table}`);
  await seed(`CREATE TABLE em_kept_${table} AS SELECT * FROM ${table}`);
  await seed(`DELETE FROM ${table}`);
}
for (const [n, status] of [[1, 'sent'], [2, 'failed'], [3, 'sent']]) {
  await seed(`INSERT INTO email_history (id, toEmail, toName, subject, body, status, error, sentAt)
    VALUES ('em-h${n}', 'a${n}@example.invalid', NULL, 'Uji ${n}', '<p>${n}</p>', '${status}', NULL, '2026-01-0${n} 08:00:00.000')`);
}

const step = (method, path, note, { body, status = 200, actor = 'super', ...rest } = {}) => ({ method, path, actor, note, body, expect: { status }, ...rest });
const post = (body, note, status = 200, rest = {}) => step('POST', URL, note, { body, status, ...rest });
const base = { smtpHost: 'smtp.example.invalid', smtpPort: '465', smtpUser: 'akun@example.invalid', fromEmail: 'isp@example.invalid' };
// Made while running, so that nothing key-like is kept in the repository.
const made = () => Math.random().toString(36).slice(2, 10);
const [first, second] = [made(), made()];

await scenario('izin', [
  step('GET', URL, 'tanpa sesi', { actor: null, status: 401 }),
  step('POST', URL, 'tanpa izin', { actor: 'viewer', status: 403, body: base }),
  step('GET', TEMPLATES, 'tanpa izin', { actor: 'viewer', status: 403 }),
  step('GET', HISTORY, 'tanpa izin', { actor: 'viewer', status: 403 }),
]);
await scenario('pengaturan', [
  step('GET', URL, 'bawaan'),
  post({ smtpHost: 'x' }, 'kurang isian', 400),
  post(base, 'baru tanpa sandi', 400),
  post({ ...base, smtpPassword: ` ${first} ${first} `, smtpSecure: true }, 'dibuat', 200, { save: { sid: 'id' } }),
  step('GET', URL, 'setelah dibuat'),
  post({ ...base, smtpPassword: '*'.repeat(8), enabled: true, fromName: '', reminderDays: '5,1', notifyExpired: false }, 'sandi tetap'),
  post({ ...base, smtpPassword: second, smtpPort: 587, reminderTime: '07:30' }, 'sandi baru'),
  post({ ...base, smtpPort: 'x' }, 'port bukan angka', 500, { statusOnly: true }),
]);
await compareTables(['email_settings']);

const own = { name: 'Uji', type: 'uji-sendiri', subject: 'Halo {{customerName}}', htmlBody: '<p>uji</p>' };
await scenario('templat', [
  step('GET', TEMPLATES, 'bawaan dibuat'),
  step('POST', TEMPLATES, 'tambah', { body: own, save: { own: 'data.id' } }),
  step('POST', TEMPLATES, 'jenis sama', { body: own, status: 500 }),
  step('POST', TEMPLATES, 'kurang isian', { body: { name: 'x' }, status: 400 }),
  step('PUT', `${TEMPLATES}/{{own}}`, 'ubah', { body: { name: 'Uji baru', subject: '', isActive: false } }),
  step('PUT', `${TEMPLATES}/{{own}}`, 'tanpa isian', { body: {} }),
  step('PUT', `${TEMPLATES}/tidak-ada`, 'tidak ada', { body: { name: 'x' }, status: 500 }),
  step('GET', TEMPLATES, 'setelah ubah'),
  step('DELETE', `${TEMPLATES}/{{own}}`, 'hapus'),
  step('DELETE', `${TEMPLATES}/{{own}}`, 'hapus lagi', { status: 500 }),
]);
await compareTables(['email_templates'], { unordered: ['email_templates'], stampedTwice: ['email_templates'] });

await scenario('riwayat', [
  step('GET', HISTORY, 'semua', { keepTimes: true }),
  step('GET', `${HISTORY}?status=sent&limit=1&page=2`, 'halaman dua', { keepTimes: true }),
  step('GET', `${HISTORY}?status=all&limit=2`, 'semua status', { keepTimes: true }),
  step('GET', `${HISTORY}?page=x`, 'halaman rusak', { status: 500 }),
  step('GET', `${HISTORY}?page=0`, 'halaman nol', { status: 500 }),
]);

for (const table of TABLES) {
  await seed(`DELETE FROM ${table}`);
  await seed(`INSERT INTO ${table} SELECT * FROM em_kept_${table}`);
  await seed(`DROP TABLE em_kept_${table}`);
}
await finish();
