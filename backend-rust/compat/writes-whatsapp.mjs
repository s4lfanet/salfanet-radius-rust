// The stored side of the WhatsApp pages (providers, templates, reminder settings, history) on both backends, each
// on its own copy of the database. Nothing is sent: no route here talks to a provider.
import { compareTables, finish, scenario, seed } from './write-diff.mjs';

const PROVIDERS = '/api/whatsapp/providers';
const TEMPLATES = '/api/whatsapp/templates';
const REMINDER = '/api/whatsapp/reminder-settings';
const HISTORY = '/api/whatsapp/history';
// Later steps share the legacy database, so everything touched is put back at the end.
const TABLES = ['whatsapp_providers', 'whatsapp_templates', 'whatsapp_reminder_settings', 'whatsapp_history'];
for (const table of TABLES) {
  await seed(`DROP TABLE IF EXISTS wa_kept_${table}`);
  await seed(`CREATE TABLE wa_kept_${table} AS SELECT * FROM ${table}`);
  await seed(`DELETE FROM ${table}`);
}
const row = (n, status, at) => seed(`INSERT INTO whatsapp_history (id, phone, message, status, response, providerName, providerType, sentAt)
  VALUES ('ws-h${n}', '62811${n}', 'Pesan uji ${n}', '${status}', NULL, 'Uji', 'fonnte', ${at})`);
await row(1, 'sent', `'2026-01-01 08:00:00.000'`);
await row(2, 'failed', `'2026-01-02 08:00:00.000'`);
await row(3, 'sent', `'2026-01-03 08:00:00.000'`);

const step = (method, path, note, { body, status = 200, actor = 'super', ...rest } = {}) => ({ method, path, actor, note, body, expect: { status }, ...rest });
// Made while running, so that nothing key-like is kept in the repository.
const made = () => Math.random().toString(36).slice(2, 12);

await scenario('izin', [
  step('GET', PROVIDERS, 'tanpa sesi', { actor: null, status: 401 }),
  step('GET', PROVIDERS, 'tanpa izin', { actor: 'viewer', status: 403 }),
  step('GET', TEMPLATES, 'tanpa izin', { actor: 'viewer', status: 403 }),
  step('PUT', REMINDER, 'tanpa izin', { actor: 'viewer', status: 403, body: {} }),
  step('GET', HISTORY, 'tanpa izin', { actor: 'viewer', status: 403 }),
]);

const one = { name: 'Utama', type: 'fonnte', apiKey: made(), apiUrl: 'https://wa.example.invalid', senderNumber: '', templateName: 'x', priority: 2 };
await scenario('penyedia', [
  step('GET', PROVIDERS, 'kosong'),
  step('POST', PROVIDERS, 'biasa', { body: one, status: 201, save: { a: 'id' } }),
  step('POST', PROVIDERS, 'meta', { body: { ...one, name: 'Meta', type: 'meta', templateName: ' tagihan ', templateLang: ' ', priority: 1, isActive: false, description: 'uji' }, status: 201, save: { b: 'id' } }),
  step('POST', PROVIDERS, 'kurang isian', { body: { name: 'x' }, status: 400 }),
  step('GET', PROVIDERS, 'urut prioritas'),
  step('PUT', `${PROVIDERS}/{{a}}`, 'ubah', { body: { name: 'Utama baru', senderNumber: '0811', description: '', templateName: ' y ', templateLang: '', isActive: false, priority: 5 } }),
  step('PUT', `${PROVIDERS}/{{b}}`, 'tanpa isian', { body: {} }),
  step('PUT', `${PROVIDERS}/tidak-ada`, 'tidak ada', { body: { name: 'x' }, status: 500 }),
  step('GET', PROVIDERS, 'setelah ubah'),
]);
await compareTables(['whatsapp_providers']);
await scenario('hapus penyedia', [
  step('DELETE', `${PROVIDERS}/{{a}}`, 'hapus'),
  step('DELETE', `${PROVIDERS}/{{a}}`, 'hapus lagi', { status: 500 }),
]);

const own = { name: 'Uji', type: 'uji-sendiri', message: 'Halo {{customerName}}' };
// The defaults are made within a few milliseconds of each other and the list is sorted by creation time, so rows
// that share one come in any order. Give each its own time, from its type, before the lists are compared.
const spread = () => seed(`UPDATE whatsapp_templates SET createdAt = TIMESTAMPADD(SECOND, CRC32(type) % 1000000, '2020-01-01')`);
await scenario('templat', [{ ...step('GET', TEMPLATES, 'bawaan dibuat'), statusOnly: true }]);
await spread();
await scenario('templat', [
  step('GET', TEMPLATES, 'bawaan'),
  step('POST', TEMPLATES, 'tambah', { body: own, save: { own: 'data.id' } }),
  step('POST', TEMPLATES, 'jenis sama', { body: own, status: 500 }),
  step('POST', TEMPLATES, 'kurang isian', { body: { name: 'x' }, status: 400 }),
  step('PUT', `${TEMPLATES}/{{own}}`, 'ubah', { body: { name: 'Uji baru', message: '', isActive: false } }),
  step('PUT', `${TEMPLATES}/{{own}}`, 'tanpa isian', { body: {} }),
  step('PUT', `${TEMPLATES}/tidak-ada`, 'tidak ada', { body: { name: 'x' }, status: 500 }),
]);
await spread();
await scenario('templat', [
  step('GET', TEMPLATES, 'setelah ubah'),
  step('DELETE', `${TEMPLATES}/{{own}}`, 'hapus'),
  step('DELETE', `${TEMPLATES}/{{own}}`, 'hapus lagi', { status: 500 }),
]);
await compareTables(['whatsapp_templates'], { unordered: ['whatsapp_templates'], stampedTwice: ['whatsapp_templates'] });

const days = { enabled: false, reminderDays: [-3, 0, 3], reminderTime: '07:30' };
const put = (body, note, status = 200, rest = {}) => step('PUT', REMINDER, note, { body, status, ...rest });
await scenario('pengingat', [
  step('GET', REMINDER, 'bawaan dibuat', { save: { rid: 'settings.id' } }),
  put({ ...days, otpEnabled: false, otpExpiry: 10, batchSize: 3, batchDelay: 0, randomize: false }, 'semua'),
  put({ ...days, otpExpiry: -1 }, 'angka tidak sah diabaikan'),
  put({ reminderDays: [], reminderTime: '07:30' }, 'enabled hilang', 400),
  put({ ...days, reminderDays: 'x' }, 'hari bukan daftar', 400),
  put({ ...days, reminderDays: [31] }, 'hari di luar batas', 400),
  put({ ...days, reminderTime: '25:00' }, 'jam salah', 400),
  step('GET', REMINDER, 'akhir'),
]);
await compareTables(['whatsapp_reminder_settings']);

await scenario('riwayat', [
  step('GET', HISTORY, 'semua', { keepTimes: true }),
  step('GET', `${HISTORY}?status=sent&limit=1&page=2`, 'halaman dua', { keepTimes: true }),
  step('GET', `${HISTORY}?search=628112`, 'cari nomor', { keepTimes: true }),
  step('GET', `${HISTORY}?search=uji%203&status=all`, 'cari pesan', { keepTimes: true }),
  step('GET', `${HISTORY}?page=0`, 'halaman nol', { status: 500, statusOnly: true }),
]);
await row(4, 'sent', 'UTC_TIMESTAMP(3)');
await scenario('riwayat 24 jam', [step('GET', HISTORY, 'satu baru')]);

for (const table of TABLES) {
  await seed(`DELETE FROM ${table}`);
  await seed(`INSERT INTO ${table} SELECT * FROM wa_kept_${table}`);
  await seed(`DROP TABLE wa_kept_${table}`);
}
await finish();
