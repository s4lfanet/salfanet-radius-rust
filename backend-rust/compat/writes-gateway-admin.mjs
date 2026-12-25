// GET/POST /api/payment-gateway/config and GET /api/payment-gateway/webhook-logs on both backends, each on its own
// copy of the database. The keys are made up for this run.
import { randomBytes } from 'node:crypto';
import { check, compareTables, finish, read, scenario, seed } from './write-diff.mjs';

const made = () => randomBytes(9).toString('hex');
const at = (day) => `2026-03-0${day} 05:06:07.089`;
const CONFIG = '/api/payment-gateway/config';
const LOGS = '/api/payment-gateway/webhook-logs';
const keys = { server: made(), client: made(), api: made() };

await seed('UPDATE payments SET gatewayId = NULL');
await seed('DELETE FROM webhook_logs');
await seed('DELETE FROM payment_gateways');
const log = (id, gateway, order, status, success, day) => seed(`INSERT INTO webhook_logs (id, gateway, orderId, status, transactionId, amount, payload, response, success, errorMessage, createdAt)
  VALUES ('${id}', '${gateway}', '${order}', '${status}', ${success ? `'t-${id}'` : 'NULL'}, ${success ? 150000 : 'NULL'}, '{"a":1}', NULL, ${success ? 1 : 0}, ${success ? 'NULL' : `'gagal'`}, '${at(day)}')`);
await log('ga_1', 'midtrans', 'INV-GA_1', 'settlement', true, 1);
await log('ga_2', 'midtrans', 'INV-GAX1', 'pending', true, 2);
await log('ga_3', 'duitku', 'TOPUP-GA-3', 'failed', false, 3);
await log('ga_4', 'tripay', 'EVC-100%', 'expire', false, 4);

const get = (path, actor = 'super', status = 200) => ({ method: 'GET', path, actor, expect: { status } });
const post = (body, note, status = 200, actor = 'super') => ({ method: 'POST', path: CONFIG, actor, body, note, expect: { status }, future: ['createdAt', 'updatedAt'] });

await scenario('izin', [
  get(CONFIG, null, 401),
  get(LOGS, null, 401),
  { ...get(CONFIG, 'viewer', 403) },
  post({ provider: 'midtrans' }, 'tanpa izin', 403, 'viewer'),
]);
await scenario('pengaturan', [
  get(CONFIG),
  post({}, 'tanpa provider', 400),
  post({ provider: '' }, 'provider kosong', 400),
  post({ provider: 'midtrans', midtransServerKey: keys.server, midtransClientKey: keys.client, midtransEnvironment: 'sandbox', isActive: true }, 'baru'),
  post({ provider: 'xendit', xenditApiKey: keys.api, xenditWebhookToken: null, isActive: false }, 'baru kedua'),
  post({ provider: 'midtrans', midtransEnvironment: 'production', isActive: false }, 'ubah sebagian'),
  post({ provider: 'midtrans', midtransClientKey: null }, 'kosongkan'),
  post({ provider: 'midtrans', tidakAda: 'x' }, 'kolom tak dikenal', 500),
  post({ provider: 'midtrans', isActive: 'ya' }, 'jenis salah', 500),
  post({ provider: 'midtrans', midtransEnvironment: null }, 'wajib dikosongkan', 500),
]);
// The list has no order of its own, so the random ids are made the same on both sides first.
await seed(`UPDATE payment_gateways SET id = CONCAT('ga_', provider)`);
await scenario('daftar', [get(CONFIG)]);
await scenario('catatan webhook', [
  get(LOGS),
  get(`${LOGS}?page=2&limit=2`),
  get(`${LOGS}?gateway=midtrans`),
  get(`${LOGS}?orderId=GA_`),
  get(`${LOGS}?orderId=100%25`),
  get(`${LOGS}?status=failed`),
  get(`${LOGS}?success=true`),
  get(`${LOGS}?success=false&gateway=tripay`),
  get(`${LOGS}?success=`),
  get(`${LOGS}?gateway=&status=&orderId=`),
]);
const names = await read('SELECT provider, name FROM payment_gateways ORDER BY provider');
check('nama gateway baru', names.legacy, names.rust);
await compareTables(['payment_gateways'], { unordered: ['payment_gateways'] });
await finish();
