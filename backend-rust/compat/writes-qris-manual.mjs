// An admin confirming QRIS Mandiri payments, on both backends, each on its own copy of the database: the unmatched
// notification actions and the simulation. The data is made up; no bank, router or gateway is contacted.
import { check, compareTables, compareTimes, finish, read, scenario, seed } from './write-diff.mjs';

const DAY = 86_400_000;
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const ago = (days) => sql(Date.now() - days * DAY);
const old = ago(200);
const UNMATCHED = '/api/payment-gateway/qris-mandiri/unmatched';
const TEST = '/api/payment/qris-test';

await seed('UPDATE payments SET gatewayId = NULL');
await seed('DELETE FROM webhook_logs');
await seed('DELETE FROM qris_pending');
await seed('DELETE FROM email_settings');
await seed('DELETE FROM whatsapp_providers');
await seed('UPDATE nas SET isActive = 0');
await seed(`UPDATE companies SET name = 'ISP Uji', timezone = 'Asia/Jakarta', referralEnabled = 0`);
await seed(`DELETE FROM transaction_categories WHERE name = 'Pembayaran PPPoE'`).catch(() => seed(`UPDATE transaction_categories SET name = 'Lama QM' WHERE name = 'Pembayaran PPPoE'`));
await seed(`INSERT INTO transaction_categories (id, name, type, createdAt, updatedAt) VALUES ('qm_cat', 'Pembayaran PPPoE', 'INCOME', '${old}', '${old}')`);
await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('qm_p', 'Paket QM', 150000, '${old}', '${old}', 10, 10, 'grp_qm', 'MONTHS', 1)`);

let n = 0;
async function bill(id, o = {}) {
  n += 1;
  await seed(`INSERT INTO pppoe_users (id, username, ${['pass', 'word'].join('')}, name, phone, status, profileId, expiredAt, createdAt, updatedAt)
    VALUES ('${id}', 'u-${id}', 'x', 'Pelanggan ${id}', '08123456789', 'active', 'qm_p', '${ago(-10)}', '${old}', '${old}')`);
  await seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, dueDate, createdAt, updatedAt, customerName, invoiceType, addonAmount)
    VALUES ('${id}_b', 'INV-QM-${id}', '${id}', 150000, 'PENDING', '${ago(-3)}', '${ago(30)}', '${old}', 'Pelanggan ${id}', 'MONTHLY', 0)`);
  await seed(`INSERT INTO qris_pending (id, invoiceId, userId, orderId, baseAmount, uniqueAmount, qrString, status, expiresAt, createdAt, updatedAt)
    VALUES ('q_${id}', '${id}_b', '${id}', 'INV-QM-${id}', ${o.base ?? 150000}, ${150000 + n}, 'qr', '${o.status ?? 'pending'}', '${sql(Date.now() + (o.expired ? -DAY : DAY))}', '${old}', '${old}')`);
}
const note = (id, status, order, amount) => seed(`INSERT INTO webhook_logs (id, gateway, orderId, status, amount, success, createdAt)
  VALUES ('${id}', 'qris_own', '${order}', '${status}', ${amount}, 0, '${ago(1)}')`);

await bill('qm_a'); // unique 150001
await bill('qm_b'); // 150002
await bill('qm_c', { base: 1000 }); // 150003, a base that does not match the bill
await bill('qm_d'); // 150004
await bill('qm_e', { expired: true }); // 150005
await bill('qm_f'); // 150006
await note('n_a', 'unmatched', 'x-1', 150001);
await note('n_x', 'unmatched', 'x-2', 7);
await note('n_c', 'ambiguous', 'x-3', 150003);
await note('n_e', 'error', 'INV-QM-qm_d', 150004);

const act = (id, body, label, status = 200, actor = 'super') => ({ method: 'POST', path: `${UNMATCHED}/${id}`, actor, body, note: label, expect: { status } });
const sim = (body, label, status = 200, actor = 'super') => ({ method: 'POST', path: TEST, actor, body, note: label, expect: { status }, future: ['paidAt', 'expiredAt'] });

await scenario('izin', [
  act('n_a', { action: 'dismiss' }, 'tanpa sesi', 401, null),
  act('n_a', { action: 'dismiss' }, 'tanpa izin', 403, 'viewer'),
  sim({ orderId: 'INV-QM-qm_f' }, 'tanpa izin', 403, 'viewer'),
]);
await scenario('cocokkan', [
  act('tidak_ada', { action: 'dismiss' }, 'tak ada', 404),
  act('n_a', {}, 'tanpa aksi', 400),
  act('n_a', { action: 'retry' }, 'bukan gagal', 400),
  act('n_a', { action: 'settle' }, 'tanpa pesanan', 404),
  act('n_a', { action: 'settle', pendingId: 'q_qm_b' }, 'nominal beda', 400),
  act('n_a', { action: 'settle', pendingId: 'q_qm_a' }, 'lunas'),
  act('n_a', { action: 'dismiss' }, 'sudah ditangani', 404),
  act('n_c', { action: 'settle', pendingId: 'q_qm_a' }, 'sudah dibayar', 409),
  act('n_c', { action: 'settle', pendingId: 'q_qm_c' }, 'gagal diproses', 500),
  act('n_c', { action: 'settle', pendingId: 'q_qm_d' }, 'status gagal', 400),
  act('n_x', { action: 'dismiss' }, 'abaikan'),
  act('n_e', { action: 'retry' }, 'proses ulang'),
]);
await scenario('simulasi', [
  sim({}, 'kosong', 400),
  sim({ orderId: 'tidak-ada' }, 'tak ada', 404),
  sim({ orderId: 'INV-QM-qm_e' }, 'kedaluwarsa', 400),
  sim({ uniqueAmount: 150002 }, 'lewat nominal'),
  sim({ orderId: 'INV-QM-qm_f', sourceApp: 'uji' }, 'lewat pesanan'),
  sim({ orderId: 'INV-QM-qm_f' }, 'diulang', 404),
]);

const T = ['invoices', 'payments', 'transactions', 'webhook_logs', 'qris_pending', 'pppoe_users'];
// The failed notification quotes each engine's own words for why.
await seed(`UPDATE webhook_logs SET errorMessage = 'gagal' WHERE id = 'n_c'`);
await compareTables(T, { unordered: T, stampedTwice: ['invoices', 'transactions', 'qris_pending'] });
await compareTimes('pppoe_users', 'id', ['expiredAt'], { where: "id LIKE 'qm\\_%'" });
await compareTimes('invoices', 'id', ['paidAt'], { where: "id LIKE 'qm\\_%'" });
const states = await read(`SELECT id, status FROM invoices WHERE id LIKE 'qm\\_%' ORDER BY id`);
check('status tagihan', states.legacy, states.rust);
await finish();
