// GET/POST /api/company on both backends, each on its own copy of the database. A different time zone is never sent:
// the legacy route would then change the clock of the machine running this.
import { compareTables, finish, scenario, seed } from './write-diff.mjs';

const URL = '/api/company';
// Later steps share the legacy database, so the company row is put back at the end.
await seed('DROP TABLE IF EXISTS companies_kept');
await seed('CREATE TABLE companies_kept AS SELECT * FROM companies');
await seed(`UPDATE companies SET timezone = 'Asia/Jakarta', qrisDeviceKey = NULL, qrisDeviceSecret = NULL`);

const get = (note, actor = 'super', status = 200) => ({ method: 'GET', path: URL, actor, note, expect: { status } });
const post = (body, note, status = 200, actor = 'super') => ({ method: 'POST', path: URL, actor, body, note, expect: { status }, drop: ['qrisDeviceKey', 'qrisDeviceSecret'] });
const all = {
  name: 'ISP Uji Perusahaan', email: 'isp@example.invalid', phone: '0811', address: 'Jl. Uji 1', baseUrl: 'https://isp.example.test',
  adminPhone: '0812', logo: '/uploads/logo.png', timezone: 'Asia/Jakarta', poweredBy: 'Uji', customerIdPrefix: 'KC-',
  speedtestUrl: ' https://speed.example.test/ ', footerAdmin: 'a', footerCustomer: 'b', footerTechnician: '', footerAgent: null,
  bankAccounts: [{ bankName: 'BNI', accountNumber: '1', accountName: 'Uji' }], invoiceGenerateDays: '10', gracePeriodDays: 99,
};

await scenario('izin', [get('tanpa sesi', null, 401), get('tanpa izin', 'viewer', 403), post(all, 'tanpa izin', 403, 'viewer')]);
await scenario('pengaturan', [
  get('awal'),
  post(all, 'semua'),
  get('setelah semua'),
  post({ bankAccounts: '[{"bankName":"BCA"}]', customerIdPrefix: 'KC-' }, 'rekening sebagai teks'),
  post({ bankAccounts: 'bukan json' }, 'rekening rusak, awalan kosong'),
  post({ speedtestUrl: 'ftp://x', invoiceGenerateDays: 0 }, 'alamat salah'),
  post({ speedtestUrl: null }, 'alamat tidak diubah'),
  post({ qrisEnabled: true, qrisDeviceKey: 'kunci-uji', qrisDeviceSecret: 'rahasia-uji', qrisStaticCode: null }, 'kolom qris'),
  get('ada kunci'),
  post({ name: null }, 'nama kosong', 500),
  post({ phone: 5 }, 'jenis salah', 500),
  get('akhir'),
]);
await compareTables(['companies']);

await seed('DELETE FROM companies');
await scenario('belum ada perusahaan', [
  get('bawaan'),
  post({ name: 'Baru', phone: '0813', footerAdmin: '' }, 'dibuat'),
  get('setelah dibuat'),
]);
await compareTables(['companies']);

await seed('DELETE FROM companies');
await seed('INSERT INTO companies SELECT * FROM companies_kept');
await seed('DROP TABLE companies_kept');
await finish();
