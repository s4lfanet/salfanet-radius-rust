// Balance top-ups on both backends, each on its own copy of the database.
import { check, compareTables, finish, mask, read, scenario, seed, weak } from './write-diff.mjs';

// The reference carries the moment of the request.
mask(/(DEPOSIT-dpst_u\d)-\d+/g, 'reference');

// The legacy route makes 21-character ids.
mask(/^[A-Za-z0-9_-]{21}$/g, '<id>');

const now = '2026-03-01 03:00:00.000';
await seed(`INSERT INTO pppoe_profiles (id, name, groupName, price, downloadSpeed, uploadSpeed, createdAt, updatedAt)
  VALUES ('dpst_p1', 'Deposit', 'dpst-grup', 150000, 10, 10, '${now}', '${now}')`);
await seed(`INSERT INTO pppoe_users (id, username, password, name, phone, status, balance, profileId, createdAt, updatedAt)
  VALUES ('dpst_u1', 'dpst1', 'sandi1', 'Deposit Satu', '6283900880001', 'active', 2500, 'dpst_p1', '${now}', '${now}'),
         ('dpst_u2', 'dpst2', 'sandi2', 'Deposit Dua', '6283900880002', 'active', 0, 'dpst_p1', '${now}', '${now}')`);

const path = (id) => `/api/admin/pppoe/users/${id}/deposit`;
const post = (note, body, status = 200, id = 'dpst_u1', actor = 'super') => ({ method: 'POST', path: path(id), actor, body, note, expect: { status } });
const get = (note, id = 'dpst_u1', status = 200, actor = 'super') => ({ method: 'GET', path: path(id), actor, note, expect: { status } });
await scenario('deposit', [
  post('tanpa sesi', { amount: 1000 }, 401, 'dpst_u1', null), get('tanpa sesi', 'dpst_u1', 401, null),
  post('viewer', { amount: 1000 }, 403, 'dpst_u1', 'viewer'), get('viewer', 'dpst_u1', 403, 'viewer'),
  get('belum ada'),
  post('bukan JSON', '{', 400), post('bukan objek', [], 422), post('kosong', {}, 422), post('nol', { amount: 0 }, 422),
  post('pecahan', { amount: -1.5 }, 422), post('teks', { amount: '1000', paymentMethod: 5, note: null }, 422),
  post('terlalu panjang', { amount: 1000, paymentMethod: 'x'.repeat(51), note: 'y'.repeat(501) }, 422),
  post('tak dikenal', { amount: 1000 }, 404, 'dpst_tidak_ada'),
  post('lewat batas', { amount: 3_000_000_000 }, 500),
  post('top up', { amount: 1250000 }),
  post('dengan catatan', { amount: 5000, paymentMethod: 'TRANSFER', note: 'titipan' }),
  get('sesudah'), get('pelanggan lain', 'dpst_u2'), get('tak dikenal', 'dpst_tidak_ada'),
]);

const both = async (label, sql) => check(label, ...Object.values(await read(sql)));
await both('saldo', `SELECT username, balance FROM pppoe_users WHERE id LIKE 'dpst%' ORDER BY username`);
const ledger = `SELECT LEFT(reference, 16) AS reference, amount, type, description, notes, createdBy FROM transactions WHERE reference LIKE 'DEPOSIT-dpst%' ORDER BY amount`;
await both('buku kas', ledger);
if ((await read(ledger)).legacy.length !== 2) weak('legacy did not book two top-ups');
await both('kategori', `SELECT name, type, description, isActive FROM transaction_categories WHERE name = 'Deposit Saldo'`);
await compareTables(['customer_app_notices'], { unordered: ['customer_app_notices'] });

await seed(`DELETE FROM transactions WHERE reference LIKE 'DEPOSIT-dpst%'`);
await seed(`DELETE FROM customer_app_notices WHERE userId LIKE 'dpst%'`);
for (const table of ['pppoe_users', 'pppoe_profiles']) await seed(`DELETE FROM ${table} WHERE id LIKE 'dpst%'`);
await finish();
