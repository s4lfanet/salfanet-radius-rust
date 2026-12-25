// POST /api/payment/create on both backends, each on its own copy of the database, against a stand-in for Midtrans,
// Xendit, Duitku and Tripay: what each is asked, what the customer is told and what is written. No real gateway is
// contacted and the keys are made up for this run. QRIS Mandiri is not in Rust yet and not exercised.
import { createServer } from 'node:http';
import { createHash, createHmac, randomBytes } from 'node:crypto';
import { bases, check, compareTables, finish, mask, read, seed, weak } from './write-diff.mjs';

const made = () => randomBytes(9).toString('hex');
const secretColumn = ['pass', 'word'].join('');
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const ago = (days) => sql(Date.now() - days * 86_400_000);
const old = ago(200);
const lit = (v) => (v === null || v === undefined ? 'NULL' : `'${String(v).replace(/'/g, "''")}'`);
mask(/\d{13}-[0-9a-f]{8}\b/g, '<order>');
mask(/-\d{13}\b/g, '-<time>');
mask(/\d{4}-\d\d-\d\dT[\d:.]+Z/g, '<iso>');

// ── The stand-in ──
const asked = { legacy: [], rust: [] };
const AT = { midtrans: 'midtrans', xendit: 'xendit', duitku: 'duitku', tripay: 'tripay' };
const REFUSE = 1111;
const PAY = 'https://pay.example.test/x';
const answers = {
  midtrans: (no) => (no ? [401, { error_messages: ['Access denied'] }] : [201, { token: 'snap-1', redirect_url: PAY }]),
  xendit: (no) => (no ? [400, { error_code: 'API_VALIDATION_ERROR', message: 'amount too small' }] : [201, { payment_session_id: 'ps-1', payment_link_url: PAY, status: 'ACTIVE' }]),
  duitku: (no) => (no ? [200, { statusCode: '-100', statusMessage: 'Minimum Payment 10000 IDR' }] : [200, { statusCode: '00', reference: 'dk-1', paymentUrl: PAY, qrString: 'QR-DUITKU' }]),
  tripay: (no) => (no ? [400, { success: false, message: 'Invalid amount' }] : [200, { success: true, data: { reference: 'tp-1', checkout_url: PAY, qr_code: 'QR-TRIPAY' } }]),
};
await new Promise((done) => createServer((req, res) => {
  let body = '';
  req.on('data', (chunk) => { body += chunk; });
  req.on('end', () => {
    const [, side, host, ...path] = req.url.split('/');
    const sent = JSON.parse(body || 'null');
    asked[side].push({ host, path: path.join('/'), auth: req.headers.authorization ?? null, sent });
    const kind = Object.keys(AT).find((k) => host.includes(k));
    const amount = sent?.transaction_details?.gross_amount ?? sent?.paymentAmount ?? sent?.amount;
    const [status, answer] = answers[kind](amount === REFUSE);
    res.writeHead(status, { 'content-type': 'application/json' });
    res.end(JSON.stringify(answer));
  });
}).listen(3202, '127.0.0.1', done));

// ── The data ──
const keys = { midtrans: made(), client: made(), xendit: made(), duitku: made(), tripay: made(), private: made() };
await seed('UPDATE payments SET gatewayId = NULL');
await seed('DELETE FROM webhook_logs');
await seed('DELETE FROM payment_gateways');
await seed(`INSERT INTO payment_gateways (id, name, provider, isActive, midtransServerKey, midtransClientKey, midtransEnvironment, createdAt, updatedAt)
  VALUES ('pc_g1', 'Midtrans', 'midtrans', 1, '${keys.midtrans}', '${keys.client}', 'sandbox', '${old}', '${old}')`);
await seed(`INSERT INTO payment_gateways (id, name, provider, isActive, xenditApiKey, createdAt, updatedAt) VALUES ('pc_g2', 'Xendit', 'xendit', 1, '${keys.xendit}', '${old}', '${old}')`);
await seed(`INSERT INTO payment_gateways (id, name, provider, isActive, duitkuMerchantCode, duitkuApiKey, duitkuEnvironment, createdAt, updatedAt)
  VALUES ('pc_g3', 'Duitku', 'duitku', 1, 'D0001', '${keys.duitku}', 'sandbox', '${old}', '${old}')`);
await seed(`INSERT INTO payment_gateways (id, name, provider, isActive, tripayMerchantCode, tripayApiKey, tripayPrivateKey, tripayEnvironment, createdAt, updatedAt)
  VALUES ('pc_g4', 'Tripay', 'tripay', 1, 'T0001', '${keys.tripay}', '${keys.private}', 'production', '${old}', '${old}')`);
await seed(`UPDATE companies SET name = 'ISP Uji', baseUrl = 'https://isp.example.test'`);
await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('pc_p', 'Paket PC', 150000, '${old}', '${old}', 10, 10, 'grp_pc', 'MONTHS', 1)`);
const customer = (id, email) => seed(`INSERT INTO pppoe_users (id, username, ${secretColumn}, name, phone, email, status, profileId, expiredAt, createdAt, updatedAt)
  VALUES ('${id}', 'u-${id}', 'x', 'Budi Santoso ${id}', '08123400000', ${lit(email)}, 'active', 'pc_p', '${ago(-10)}', '${old}', '${old}')`);
await customer('pc_a', 'budi@example.test');
await customer('pc_b', null);
const invoice = (id, user, o = {}) => seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, dueDate, createdAt, updatedAt, customerName, customerPhone, invoiceType, addonAmount, paymentToken)
  VALUES ('${id}', 'INV-PC-${id}', ${lit(user)}, ${o.amount ?? 150000}, '${o.status ?? 'PENDING'}', '${ago(-3)}', '${old}', '${old}', ${lit(o.name ?? 'Tagihan')}, NULL, 'MONTHLY', 0, ${lit(o.token === undefined ? `tok-${id}` : o.token)})`);
await invoice('pc_1', 'pc_a');
await invoice('pc_2', 'pc_b');
await invoice('pc_orphan', null, { name: 'Bekas Pelanggan' });
await invoice('pc_no', 'pc_a', { amount: REFUSE });
await invoice('pc_paid', 'pc_a', { status: 'PAID' });
await invoice('pc_bare', 'pc_a', { token: null });
await seed(`INSERT INTO hotspot_profiles (id, name, costPrice, sellingPrice, speed, validityUnit, validityValue, createdAt, updatedAt)
  VALUES ('pc_hp', 'Harian PC', 4000, 5000, '5M/5M', 'DAYS', 1, '${old}', '${old}')`);
const order = (id, o = {}) => seed(`INSERT INTO voucher_orders (id, orderNumber, profileId, quantity, customerName, customerPhone, totalAmount, status, paymentToken, createdAt, updatedAt)
  VALUES ('${id}', 'EVC-PC-${id}', 'pc_hp', 2, 'Pembeli PC', '08127000000', ${o.amount ?? 10000}, '${o.status ?? 'PENDING'}', 'vt-${id}', '${o.created ?? ago(0.1)}', '${old}')`);
await order('pc_v1');
await order('pc_vno', { amount: REFUSE });
await order('pc_vold', { created: ago(2) });
await order('pc_vpaid', { status: 'PAID' });

// ── Requests ──
let caller = 0;
const send = async (side, body, ip, headers = {}) => {
  const response = await fetch(`${bases[side]}/api/payment/create`, { method: 'POST', headers: { 'content-type': 'application/json', 'x-forwarded-for': ip, ...headers }, body: typeof body === 'string' ? body : JSON.stringify(body), signal: AbortSignal.timeout(60_000) });
  const text = await response.text();
  let answer;
  try { answer = JSON.parse(text); } catch { answer = text; }
  return { status: response.status, body: answer };
};
const stable = (value) => (value && typeof value === 'object' && !Array.isArray(value)
  ? Object.fromEntries(Object.keys(value).sort().map((k) => [k, stable(value[k])]))
  : Array.isArray(value) ? value.map(stable) : value);
// Order ids, times and ids differ on each side; signatures over them are checked, then left out.
const plain = (value) => JSON.parse(JSON.stringify(stable(value))
  .replace(/\d{13}-[0-9a-f]{8}/g, '<order>').replace(/-\d{13}(?=\D)/g, '-<time>').replace(/\d{4}-\d\d-\d\dT[\d:.]+Z/g, '<iso>'));
const signed = (label, side, call) => {
  const { sent } = call;
  if (!sent?.signature) return call;
  const expected = call.host.includes('duitku')
    ? createHash('md5').update(`D0001${sent.merchantOrderId}${sent.paymentAmount}${keys.duitku}`).digest('hex')
    : createHmac('sha256', keys.private).update(`T0001${sent.merchant_ref}${sent.amount}`).digest('hex');
  check(`${label}: tanda tangan ${side}`, sent.signature === expected, true);
  const rest = { ...sent, signature: '<signature>' };
  if (rest.expired_time) {
    const ahead = rest.expired_time - Date.now() / 1000;
    check(`${label}: batas waktu ${side}`, ahead > 86_000 && ahead < 86_500, true);
    rest.expired_time = '<time>';
  }
  return { ...call, sent: rest };
};
const pay = async (label, status, body, { calls = 0, headers } = {}) => {
  caller += 1;
  const ip = `198.51.100.${caller}`;
  const [a, b] = [await send('legacy', body, ip, headers), await send('rust', body, ip, headers)];
  if (a.status !== status) weak(`${label}: legacy said ${a.status} ${JSON.stringify(a.body).slice(0, 300)}`);
  const hidden = (answer) => (answer.body?.paymentId ? { ...answer, body: { ...answer.body, paymentId: '<id>' } } : answer);
  check(`${label} → ${a.status}`, plain(hidden(a)), plain(hidden(b)));
  if (asked.legacy.length !== calls) weak(`${label}: legacy asked a gateway ${asked.legacy.length} times, expected ${calls}`);
  const [x, y] = ['legacy', 'rust'].map((side) => plain(asked[side].map((call) => signed(label, side, call))));
  check(`${label}: permintaan ke gateway`, x, y);
  asked.legacy.length = asked.rust.length = 0;
};

// ── Refused ──
await pay('bukan JSON', 400, '{');
await pay('bukan objek', 400, []);
await pay('kosong', 400, {});
await pay('gateway tak dikenal', 400, { invoiceId: 'pc_1', gateway: 'gopay' });
await pay('tipe salah', 400, { invoiceId: 5, gateway: 'cash', paymentMethod: null });
await pay('terlalu panjang', 400, { invoiceId: '', gateway: 'cash', paymentToken: 'x'.repeat(129), type: 'lain' });
await pay('nominal salah', 400, { orderNumber: 'x', amount: -5, gateway: 'cash' });
await pay('nominal pecahan', 400, { orderNumber: 'x', amount: 1.5, gateway: 'cash' });
await pay('tagihan tak ada', 404, { invoiceId: 'tidak_ada', gateway: 'midtrans' });
await pay('sudah lunas', 400, { invoiceId: 'pc_paid', gateway: 'midtrans' });
await pay('tanpa token tagihan', 400, { invoiceId: 'pc_bare', gateway: 'midtrans' });
await pay('token salah', 403, { invoiceId: 'pc_1', gateway: 'midtrans', paymentToken: 'salah' });
await seed(`UPDATE payment_gateways SET isActive = 0 WHERE id = 'pc_g4'`);
await pay('gateway mati', 400, { invoiceId: 'pc_1', gateway: 'tripay' });
await seed(`UPDATE payment_gateways SET isActive = 1 WHERE id = 'pc_g4'`);
await pay('voucher tanpa nomor', 400, { invoiceId: 'pc_1', type: 'voucher', gateway: 'midtrans' });
await pay('voucher tak ada', 404, { type: 'voucher', orderNumber: 'EVC-PC-nihil', amount: 1, gateway: 'midtrans' });
await pay('voucher sudah lunas', 400, { type: 'voucher', orderNumber: 'EVC-PC-pc_vpaid', amount: 10000, gateway: 'midtrans' });
await pay('voucher kedaluwarsa', 400, { type: 'voucher', orderNumber: 'EVC-PC-pc_vold', amount: 10000, gateway: 'midtrans' });

// ── Made ──
for (const gateway of ['midtrans', 'xendit', 'duitku', 'tripay']) {
  await pay(`tagihan ${gateway}`, 200, { invoiceId: 'pc_1', gateway, paymentToken: 'tok-pc_1' }, { calls: 1 });
  await pay(`tagihan ${gateway} tanpa e-mail, kanal dipilih`, 200, { invoiceId: 'pc_2', gateway, paymentMethod: 'OV' }, { calls: 1 });
  await pay(`tagihan ${gateway} tanpa pelanggan`, 200, { invoiceId: 'pc_orphan', gateway }, { calls: 1 });
  await pay(`tagihan ${gateway} ditolak`, gateway === 'duitku' ? 400 : 500, { invoiceId: 'pc_no', gateway }, { calls: 1 });
  await pay(`voucher ${gateway}`, 200, { type: 'voucher', orderNumber: 'EVC-PC-pc_v1', amount: 10000, gateway }, { calls: 1 });
  await pay(`voucher ${gateway} ditolak`, 500, { type: 'voucher', orderNumber: 'EVC-PC-pc_vno', amount: REFUSE, gateway }, { calls: 1 });
}
for (const gateway of ['manual', 'cash', 'transfer']) {
  await pay(`tagihan ${gateway}`, 200, { invoiceId: 'pc_2', gateway });
}
// With only a local address saved, the address the request came to is used.
await seed(`UPDATE companies SET baseUrl = 'http://localhost:3000'`);
await pay('alamat dari permintaan', 200, { invoiceId: 'pc_1', gateway: 'midtrans' }, { calls: 1, headers: { 'x-forwarded-host': 'bayar.example.test', 'x-forwarded-proto': 'https' } });

const T = ['payment_attempts', 'payments', 'webhook_logs', 'invoices'];
await compareTables(T, { unordered: T, stampedTwice: ['payment_attempts', 'webhook_logs', 'payments'] });

// ── Meant to differ ──
// A link leaves the bill's payment row `pending`. When the gateway then says it is paid, legacy leaves it so; Rust
// finishes it.
await invoice('pc_settle', 'pc_a');
const settle = async (side) => {
  const made = await send(side, { invoiceId: 'pc_settle', gateway: 'midtrans' }, '198.51.100.240');
  const id = made.body.orderId;
  const notice = { order_id: id, status_code: '200', gross_amount: '150000.00', transaction_status: 'settlement', payment_type: 'bank_transfer', transaction_id: `trx-${side}`,
    signature_key: createHash('sha512').update(`${id}200150000.00${keys.midtrans}`).digest('hex') };
  const response = await fetch(`${bases[side]}/api/payment/webhook`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(notice), signal: AbortSignal.timeout(60_000) });
  return response.status;
};
check('webhook setelah link', await settle('legacy'), await settle('rust'));
const row = await read(`SELECT i.status AS bill, p.status, p.method, p.amount FROM invoices i JOIN payments p ON p.invoiceId = i.id WHERE i.id = 'pc_settle'`);
const flat = (rows) => rows.map((r) => [r.bill, r.status, r.method, Number(r.amount)]);
check('lunas: Node membiarkan pending', flat(row.legacy), [['PAID', 'pending', 'midtrans_snap', 150000]]);
check('lunas: Rust menyelesaikan', flat(row.rust), [['PAID', 'completed', 'midtrans_bank_transfer', 150000]]);
asked.legacy.length = asked.rust.length = 0;

// Five a minute for one address.
const tries = async (side) => {
  const statuses = [];
  for (let i = 0; i < 6; i += 1) statuses.push((await send(side, {}, '198.51.100.250')).status);
  return statuses;
};
const [a, b] = [await tries('legacy'), await tries('rust')];
if (a[5] !== 429) weak(`rate limit: legacy said ${a.join(',')}`);
check('batas 5 per menit', a, b);
const get = async (side) => {
  const response = await fetch(`${bases[side]}/api/payment/create`, { signal: AbortSignal.timeout(60_000) });
  return { status: response.status, body: await response.json() };
};
check('GET ditolak', await get('legacy'), await get('rust'));
await finish();
