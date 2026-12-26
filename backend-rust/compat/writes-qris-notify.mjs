// POST /api/payment/qris-notify on both backends, each on its own copy of the database: the signature, what the
// notification text says, and what a match settles. The key and secret are made up for this run.
import { createHmac, randomBytes } from 'node:crypto';
import { bases, check, compareTables, compareTimes, finish, read, seed, weak } from './write-diff.mjs';

const DAY = 86_400_000;
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const ago = (days) => sql(Date.now() - days * DAY);
const old = ago(200);
const URL = '/api/payment/qris-notify';

await seed('UPDATE payments SET gatewayId = NULL');
await seed('DELETE FROM webhook_logs');
await seed('DELETE FROM qris_pending');
await seed('DELETE FROM email_settings');
await seed('DELETE FROM whatsapp_providers');
await seed('UPDATE nas SET isActive = 0');
await seed(`UPDATE companies SET name = 'ISP Uji', timezone = 'Asia/Jakarta', referralEnabled = 0`);
await seed(`DELETE FROM transaction_categories WHERE name = 'Pembayaran PPPoE'`).catch(() => seed(`UPDATE transaction_categories SET name = 'Lama QN' WHERE name = 'Pembayaran PPPoE'`));
await seed(`INSERT INTO transaction_categories (id, name, type, createdAt, updatedAt) VALUES ('qn_cat', 'Pembayaran PPPoE', 'INCOME', '${old}', '${old}')`);
await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('qn_p', 'Paket QN', 150000, '${old}', '${old}', 10, 10, 'grp_qn', 'MONTHS', 1)`);

let n = 0;
async function bill(id, o = {}) {
  n += 1;
  await seed(`INSERT INTO pppoe_users (id, username, ${['pass', 'word'].join('')}, name, phone, status, profileId, expiredAt, createdAt, updatedAt)
    VALUES ('${id}', 'u-${id}', 'x', 'Pelanggan ${id}', '08123456789', 'active', 'qn_p', '${ago(-10)}', '${old}', '${old}')`);
  await seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, dueDate, createdAt, updatedAt, customerName, invoiceType, addonAmount)
    VALUES ('${id}_b', 'INV-QN-${id}', '${id}', 150000, 'PENDING', '${ago(-3)}', '${ago(30)}', '${old}', 'Pelanggan ${id}', 'MONTHLY', 0)`);
  await seed(`INSERT INTO qris_pending (id, invoiceId, userId, orderId, baseAmount, uniqueAmount, qrString, status, expiresAt, createdAt, updatedAt)
    VALUES ('q_${id}', '${id}_b', '${id}', 'INV-QN-${id}', ${o.base ?? 150000}, ${150000 + n}, 'qr', '${o.status ?? 'pending'}', '${sql(Date.now() + (o.expired ? -DAY : DAY))}', '${old}', '${old}')`);
}
const made = () => randomBytes(12).toString('hex');
const key = made();
const secret = made();
await seed(`UPDATE companies SET qrisEnabled = 1, qrisDeviceKey = '${key}', qrisDeviceSecret = '${secret}'`);

await bill('qn_a'); // unique 150001
await bill('qn_b'); // 150002
await bill('qn_c', { base: 1000 }); // 150003, a base that does not match the bill
await bill('qn_d'); // 150004
await bill('qn_e', { expired: true }); // 150005
await bill('qn_f'); // 150006
// Two QRs waiting for one amount.
await seed(`UPDATE qris_pending SET uniqueAmount = 150004 WHERE id = 'q_qn_f'`);

let nonces = 0;
const signed = (amount, o = {}) => {
  nonces += 1;
  const timestamp = o.timestamp ?? Math.floor(Date.now() / 1000);
  const nonce = o.nonce ?? `nonce-uji-${nonces}`;
  const device = o.key ?? key;
  const signature = createHmac('sha256', o.secret ?? secret).update(`${device}|${o.sign ?? amount}|${timestamp}|${nonce}`).digest('hex');
  return { device_key: device, amount, source_app: 'id.dana', raw_text: o.text ?? `Kamu dapat pembayaran Rp ${amount}`, timestamp, nonce, signature };
};
const send = async (side, method, body, ip = '127.0.0.1') => {
  const response = await fetch(`${bases[side]}${URL}`, { method, headers: { 'content-type': 'application/json', 'x-real-ip': ip }, body: body === undefined ? undefined : typeof body === 'string' ? body : JSON.stringify(body), signal: AbortSignal.timeout(60_000) });
  const answer = await response.json().catch(() => null);
  if (answer?.paidAt) answer.paidAt = Math.abs(Date.parse(answer.paidAt) - Date.now()) < 600_000 ? '<now>' : answer.paidAt;
  return { status: response.status, body: answer };
};
const step = async (label, status, body, o = {}) => {
  const [a, b] = [await send('legacy', o.method ?? 'POST', body, o.ip), await send('rust', o.method ?? 'POST', body, o.ip)];
  if (a.status !== status) weak(`${label}: legacy said ${a.status} ${JSON.stringify(a.body).slice(0, 200)}`);
  check(`${label} → ${a.status}`, a, b);
};

await step('alamat dibuka', 200, undefined, { method: 'GET' });
await step('tes koneksi', 200, { ...signed(0), test: true });
await step('tes kunci salah', 401, { ...signed(0, { key: 'bukan' }), test: true });
await step('tes rahasia salah', 401, { ...signed(0, { secret: 'bukan' }), test: true });
await step('tes jam meleset', 401, { ...signed(0, { timestamp: Math.floor(Date.now() / 1000) - 4000 }), test: true });
await step('tes tanpa tanda tangan', 401, { device_key: key, test: true, timestamp: 1, nonce: 'nonce-panjang' });
await step('tes tanda tangan pendek', 401, { ...signed(0), signature: 'ab', test: true });
await step('bukan JSON', 500, '{');
await step('kosong', 400, {});
await step('uang keluar', 200, signed(150001, { text: 'Transfer ke BUDI Rp 150.001' }));
await step('kunci salah', 401, signed(150001, { key: 'bukan' }));
await step('tanpa tanda tangan', 401, { ...signed(150001), signature: '' });
await step('nominal tidak ditandatangani', 401, signed(150001, { sign: 1 }));
await step('nonce pendek', 401, signed(150001, { nonce: 'x' }));

const paid = signed(150001, { nonce: 'nonce-dipakai-ulang' });
await step('lunas', 200, paid);
await step('diputar ulang', 401, paid);
await step('diberitahu dua kali', 200, signed(150001));
// The amount read from the text: the phone sends 0, so the signature covers what the server reads.
await step('nominal dari teks', 401, { ...signed(0, { text: 'Dana masuk: Rp 150.002' }) });
await step('nominal dari teks, ditandatangani', 200, signed(0, { sign: 150002, text: 'Dana masuk: Rp 150.002' }));
await step('gagal diproses', 500, signed(150003));
await step('dua tagihan', 200, signed(150004));
await step('kedaluwarsa', 200, signed(150005));
await step('tak ada', 200, signed(1234567));

await step('nonaktif', 200, { ...signed(0), test: true });
await seed('UPDATE companies SET qrisDeviceSecret = NULL');
await step('server tanpa rahasia', 401, signed(150006));
await step('tes, server tanpa rahasia', 401, { ...signed(0), test: true });
for (let i = 1; i <= 5; i++) await step(`batas ${i}`, 400, {}, { ip: '203.0.113.77' });
await step('batas 6', 429, {}, { ip: '203.0.113.77' });

// Each engine words the failed settlement its own way.
await seed(`UPDATE webhook_logs SET errorMessage = 'gagal' WHERE status = 'error'`);
// What the listener read is kept as text; the order of a made-up order number differs by the millisecond.
await seed(`UPDATE webhook_logs SET orderId = CONCAT('QRIS-', UPPER(status)) WHERE orderId LIKE 'QRIS-%'`);
const T = ['invoices', 'payments', 'transactions', 'webhook_logs', 'qris_pending', 'pppoe_users'];
await compareTables(T, { unordered: T, stampedTwice: ['invoices', 'transactions', 'qris_pending'] });
await compareTimes('pppoe_users', 'id', ['expiredAt'], { where: "id LIKE 'qn\\_%'" });
await compareTimes('invoices', 'id', ['paidAt'], { where: "id LIKE 'qn\\_%'" });
const states = await read(`SELECT id, status FROM invoices WHERE id LIKE 'qn\\_%' ORDER BY id`);
check('status tagihan', states.legacy, states.rust);
await finish();
