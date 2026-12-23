// Settlement confirmation and assignment on both backends, each on its own copy of the database:
//   POST /api/collector/setoran/confirm        (by payment, bulk)
//   POST|DELETE /api/collector/confirm-settlement (by collector and day)
//   POST /api/collector/setoran/unassigned     (attribute a paid bill nobody had claimed)
// Compared: the responses, the invoices, the day records and the notification rows left behind.
// Known gap: the legacy side also sends web push and FCM; Rust only writes the notification row.
import { compareTables, checkRowTimes, finish, scenario, seed } from './write-diff.mjs';

const DAY = 86_400_000;
const jakartaDay = (k) => new Date(Date.now() - k * DAY + 7 * 3_600_000).toISOString().slice(0, 10);
const utc = (day, time) => new Date(`${day}T${time}+07:00`).toISOString().replace('T', ' ').slice(0, 23);
const old = new Date(Date.now() - 20 * DAY).toISOString().replace('T', ' ').slice(0, 23);
const [d1, d2, d3] = [jakartaDay(4), jakartaDay(3), jakartaDay(2)];

for (const [id, active] of [['wc_a', 1], ['wc_b', 1], ['wc_off', 0]]) {
  await seed(`INSERT INTO admin_users (id, username, password, name, role, isActive, createdAt, updatedAt)
              VALUES ('${id}', '${id}', 'x', 'Kolektor ${id}', 'COLLECTOR', ${active}, '${old}', '${old}')`);
}
let n = 0;
const invoice = (id, collector, day, time, method, amount, extra = '') => {
  n++;
  const paid = utc(day, time);
  return seed(`INSERT INTO invoices (id, invoiceNumber, amount, status, dueDate, paidAt, createdAt, updatedAt, paid_by_id, paymentMethod,
      customerName, invoiceType, addonAmount ${extra ? ', ' + extra.split('|')[0] : ''})
    VALUES ('${id}', 'WS-${n}', ${amount}, 'PAID', '${old}', '${paid}', '${old}', '${old}', ${collector ? `'${collector}'` : 'NULL'},
      ${method ? `'${method}'` : 'NULL'}, 'Pelanggan ${n}', 'MONTHLY', 0 ${extra ? ', ' + extra.split('|')[1] : ''})`);
};
await invoice('ws_1', 'wc_a', d1, '08:00:00', 'cash', 100000);
await invoice('ws_2', 'wc_a', d1, '09:00:00', 'transfer', 150000);
await invoice('ws_3', 'wc_a', d1, '23:59:59.999', 'cash', 50000);
await invoice('ws_4', 'wc_a', d2, '00:00:00', 'cash', 70000);
await invoice('ws_5', 'wc_a', d2, '10:00:00', 'discount', 20000);
await invoice('ws_6', 'wc_b', d2, '11:00:00', 'cash', 80000);
await invoice('ws_7', 'wc_b', d2, '12:00:00', 'qris', 90000);
await invoice('ws_8', 'wc_b', d3, '08:00:00', 'cash', 60000, `settlement_confirmed_by, settlement_confirmed_at|'super', '${old}'`);
await invoice('ws_9', 'wc_off', d3, '09:00:00', 'cash', 40000);
await invoice('ws_10', null, d1, '10:00:00', 'cash', 30000);
await invoice('ws_11', null, d2, '10:00:00', 'transfer', 35000);
await invoice('ws_12', null, d2, '11:00:00', 'qris', 45000);
await seed(`INSERT INTO invoices (id, invoiceNumber, amount, status, dueDate, createdAt, updatedAt, paid_by_id, customerName, invoiceType, addonAmount)
            VALUES ('ws_pending', 'WS-P', 1000, 'PENDING', '${old}', '${old}', '${old}', 'wc_a', 'Belum bayar', 'MONTHLY', 0)`);
await seed(`INSERT INTO collector_settlement_confirmations (id, collector_id, date, confirmed_by, confirmedAt, createdAt)
            VALUES ('wd_1', 'wc_b', '${d2}', 'finance', '${old}', '${old}')`);

const post = (path, body, actor = 'super', extra = {}) => ({ method: 'POST', path, actor, body, ...extra });
const confirm = (body, actor, extra) => post('/api/collector/setoran/confirm', body, actor, extra);
const day = (body, actor, extra) => post('/api/collector/confirm-settlement', body, actor, extra);
const assign = (body, actor, extra) => post('/api/collector/setoran/unassigned', body, actor, extra);

await scenario('setoran/confirm: akses dan isi', [
  confirm({ invoiceIds: ['ws_1'], confirm: true }, null, { note: 'tanpa login' }),
  confirm({ invoiceIds: ['ws_1'], confirm: true }, 'viewer', { note: 'tanpa izin' }),
  confirm({ invoiceIds: ['ws_1'], confirm: true }, 'collector', { note: 'kolektor sendiri' }),
  confirm({}, 'super', { note: 'kosong' }),
  confirm({ invoiceIds: [], confirm: true }, 'super', { note: 'daftar kosong' }),
  confirm({ invoiceIds: 'ws_1', confirm: true }, 'super', { note: 'bukan daftar' }),
  confirm({ invoiceIds: [1], confirm: true }, 'super', { note: 'isi bukan teks' }),
  confirm({ invoiceIds: Array.from({ length: 501 }, (_, i) => `x${i}`), confirm: true }, 'super', { note: '501' }),
  confirm({ invoiceIds: ['ws_1'] }, 'super', { note: 'tanpa confirm' }),
  confirm({ invoiceIds: ['ws_1'], confirm: 'true' }, 'super', { note: 'confirm bukan boolean' }),
  confirm('{', 'super', { note: 'JSON rusak' }),
  confirm({ invoiceIds: ['nope'], confirm: true }, 'super', { note: 'tidak ada' }),
  confirm({ invoiceIds: ['ws_5', 'ws_10', 'ws_pending'], confirm: true }, 'super', { note: 'diskon, tanpa kolektor, belum lunas: 0' }),
]);

await scenario('setoran/confirm: konfirmasi dan batal', [
  confirm({ invoiceIds: ['ws_1', 'ws_2', 'ws_6', 'ws_9'], confirm: true }, 'super', { note: '4 dikonfirmasi, 3 kolektor' }),
  confirm({ invoiceIds: ['ws_1', 'ws_2'], confirm: true }, 'finance', { note: 'sudah dikonfirmasi: tidak diubah' }),
  confirm({ invoiceIds: ['ws_8', 'ws_3'], confirm: true }, 'super', { note: 'satu sudah, satu belum' }),
  confirm({ invoiceIds: ['ws_6'], confirm: false }, 'super', { note: 'batal; hari wc_b d2 punya catatan hari' }),
  confirm({ invoiceIds: ['ws_6'], confirm: false }, 'super', { note: 'batal lagi: tetap sukses' }),
  confirm({ invoiceIds: ['ws_1', 'ws_1', 'ws_2'], confirm: false }, 'super', { note: 'id ganda' }),
]);
await compareTables(['invoices', 'collector_settlement_confirmations', 'collector_notifications'], { unordered: ['collector_notifications'] }); // one per collector, written in any order
await checkRowTimes('collector_notifications');

await scenario('setoran/confirm-settlement: hari', [
  day({ collectorId: 'wc_a', date: d1 }, null, { note: 'tanpa login' }),
  day({ collectorId: 'wc_a', date: d1 }, 'viewer', { note: 'tanpa izin' }),
  day({}, 'super', { note: 'kosong' }),
  day({ collectorId: 'wc_a' }, 'super', { note: 'tanpa tanggal' }),
  day({ collectorId: 5, date: d1 }, 'super', { note: 'collectorId bukan teks' }),
  day('{', 'super', { note: 'JSON rusak' }),
  day({ collectorId: 'wc_a', date: d2 }, 'super', { note: 'konfirmasi hari d2' }),
  day({ collectorId: 'wc_a', date: d2 }, 'finance', { note: 'ulang: catatan diperbarui' }),
  day({ collectorId: 'wc_a', date: d1 }, 'super', { note: 'hari d1' }),
  day({ collectorId: 'wc_nobody', date: d1 }, 'super', { note: 'kolektor tidak ada' }),
  day({ collectorId: 'wc_off', date: d3 }, 'super', { note: 'kolektor nonaktif' }),
  day({ collectorId: 'wc_a', date: '2026-02-30' }, 'super', { note: 'tanggal luap' }),
  { method: 'DELETE', path: '/api/collector/confirm-settlement', actor: 'super', note: 'tanpa parameter' },
  { method: 'DELETE', path: `/api/collector/confirm-settlement?collectorId=wc_a&date=${d2}`, actor: 'viewer', note: 'tanpa izin' },
  { method: 'DELETE', path: `/api/collector/confirm-settlement?collectorId=wc_a&date=${d2}`, actor: 'super', note: 'batal hari' },
  { method: 'DELETE', path: `/api/collector/confirm-settlement?collectorId=wc_a&date=${d2}`, actor: 'super', note: 'batal lagi' },
  { method: 'DELETE', path: `/api/collector/confirm-settlement?collectorId=wc_b&date=${d2}`, actor: 'super', note: 'catatan hari seed' },
]);
await compareTables(['invoices', 'collector_settlement_confirmations', 'collector_notifications'], { unordered: ['collector_notifications'] }); // one per collector, written in any order
await checkRowTimes('collector_settlement_confirmations');

await scenario('setoran/unassigned: catat ke kolektor', [
  assign({ invoiceId: 'ws_10', collectorId: 'wc_a' }, null, { note: 'tanpa login' }),
  assign({ invoiceId: 'ws_10', collectorId: 'wc_a' }, 'viewer', { note: 'tanpa izin' }),
  assign({}, 'super', { note: 'kosong' }),
  assign({ invoiceId: 'ws_10' }, 'super', { note: 'tanpa kolektor' }),
  assign('{', 'super', { note: 'JSON rusak' }),
  assign({ invoiceId: 'ws_10', collectorId: 'wc_off' }, 'super', { note: 'kolektor nonaktif' }),
  assign({ invoiceId: 'ws_10', collectorId: 'finance' }, 'super', { note: 'bukan kolektor' }),
  assign({ invoiceId: 'ws_10', collectorId: 'nope' }, 'super', { note: 'tidak ada' }),
  assign({ invoiceId: 'nope', collectorId: 'wc_a' }, 'super', { note: 'invoice tidak ada' }),
  assign({ invoiceId: 'ws_pending', collectorId: 'wc_b' }, 'super', { note: 'belum lunas (sudah ada kolektor)' }),
  assign({ invoiceId: 'ws_1', collectorId: 'wc_b' }, 'super', { note: 'sudah punya kolektor' }),
  assign({ invoiceId: 'ws_10', collectorId: 'wc_a' }, 'super', { note: 'berhasil' }),
  assign({ invoiceId: 'ws_10', collectorId: 'wc_b' }, 'super', { note: 'kedua kali: 409' }),
  assign({ invoiceId: 'ws_11', collectorId: 'wc_b' }, 'finance', { note: 'finance bisa; metode transfer jadi cash' }),
]);
await compareTables(['invoices', 'collector_settlement_confirmations', 'collector_notifications'], { unordered: ['collector_notifications'] }); // one per collector, written in any order
await checkRowTimes('collector_notifications');
await finish();
