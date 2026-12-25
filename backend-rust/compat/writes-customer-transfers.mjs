// The portal's /api/customer/payment-methods and /api/customer/payments on both backends, each on its own copy of the
// database and upload folder (LEGACY_UPLOADS, RUST_UPLOADS), with a stand-in for Duitku and Tripay. No real gateway is contacted and the keys are made up for this run.
import { createServer } from 'node:http';
import { readFileSync, readdirSync } from 'node:fs';
import { createHash, randomBytes } from 'node:crypto';
import { bases, check, compareTables, finish, mask, read, seed, weak } from './write-diff.mjs';

const made = () => randomBytes(9).toString('hex');
const secretColumn = ['pass', 'word'].join('');
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const ago = (days) => sql(Date.now() - days * 86_400_000);
const old = ago(200);
const at = (day) => `2026-03-0${day} 05:06:07.089`;
const lit = (v) => (v === null || v === undefined ? 'NULL' : `'${String(v).replace(/'/g, "''")}'`);
const keys = { duitku: made(), tripay: made(), private: made() };

// ── The stand-in ──
const asked = { legacy: [], rust: [] };
let mode = 'list';
await new Promise((done) => createServer((req, res) => {
  let body = '';
  req.on('data', (chunk) => { body += chunk; });
  req.on('end', () => {
    const [, side, host, ...path] = req.url.split('/');
    asked[side].push({ host, path: path.join('/'), method: req.method, auth: req.headers.authorization ?? null, sent: JSON.parse(body || 'null') });
    const duitku = { paymentFee: [{ paymentMethod: 'SP', paymentName: 'ShopeePay', totalFee: '700', paymentImage: 'https://img.example.test/sp.png' }, { paymentMethod: 'BC', paymentName: 'BCA VA' }] };
    const tripay = { success: true, data: [
      { code: 'BRIVA', name: 'BRI VA', active: true, fee_flat: 4000, fee_percent: 0, icon_url: 'https://img.example.test/bri.png' },
      { code: 'QRIS', name: 'QRIS', active: true, fee_flat: 750, fee_percent: '0.70' },
      { code: 'MATI', name: 'Mati', active: false },
      { code: 'POLOS', name: 'Polos', active: 1 },
    ] };
    const listed = host.includes('duitku') ? duitku : tripay;
    const [status, answer] = { list: [200, listed], error: [400, { message: 'no', Message: 'no' }] }[mode];
    res.writeHead(status, { 'content-type': 'application/json' });
    res.end(JSON.stringify(answer));
  });
}).listen(3202, '127.0.0.1', done));

// ── The data ──
await seed('UPDATE payments SET gatewayId = NULL');
await seed('DELETE FROM payment_gateways');
await seed('DELETE FROM notifications');
await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('ct_p', 'Paket CT', 150000, '${old}', '${old}', 10, 10, 'grp_ct', 'MONTHS', 1)`);
for (const id of ['ct_a', 'ct_b']) {
  await seed(`INSERT INTO pppoe_users (id, username, ${secretColumn}, name, phone, status, profileId, createdAt, updatedAt)
    VALUES ('${id}', 'u-${id}', 'x', 'Budi ${id}', '0812340${id}', 'active', 'ct_p', '${old}', '${old}')`);
  await seed(`INSERT INTO customer_sessions (id, userId, phone, token, verified, expiresAt, createdAt, updatedAt) VALUES ('s_${id}', '${id}', '0855', 'uji-${id}', 1, '${ago(-1)}', '${old}', '${old}')`);
}
const invoice = (id, o = {}) => seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, dueDate, createdAt, updatedAt, invoiceType, addonAmount, paidAt)
  VALUES ('${id}', 'INV-${id}', '${o.user ?? 'ct_a'}', 150000, '${o.status ?? 'PENDING'}', '${at(9)}', '${at(o.day ?? 1)}', '${old}', 'MONTHLY', 0, ${o.status === 'PAID' ? `'${at(8)}'` : 'NULL'})`);
await invoice('ct_gate', { status: 'PAID', day: 1 });
await invoice('ct_admin', { status: 'PAID', day: 2 });
await invoice('ct_approved', { status: 'PAID', day: 3 });
await invoice('ct_waiting', { day: 4 });
await invoice('ct_rejected', { day: 5 });
await invoice('ct_open', { day: 6 });
await invoice('ct_new', { day: 7 });
await invoice('ct_other', { user: 'ct_b', status: 'PAID' });
await seed(`INSERT INTO payments (id, invoiceId, amount, method, status, paidAt, createdAt) VALUES ('ct_pay', 'ct_gate', 150000, 'midtrans_bank_transfer', 'completed', '${at(8)}', '${at(8)}')`);
const manual = (id, bill, status, o = {}) => seed(`INSERT INTO manual_payments (id, userId, invoiceId, amount, paymentDate, bankName, accountNumber, accountName, receiptImage, notes, status, approvedAt, rejectionReason, createdAt, updatedAt)
  VALUES ('${id}', 'ct_a', '${bill}', 150000, '${at(6)}', 'BCA', ${lit(o.account)}, 'Budi', ${lit(o.proof)}, ${lit(o.notes)}, '${status}', ${o.decided ? `'${at(7)}'` : 'NULL'}, ${lit(o.reason)}, '${at(6)}', '${old}')`);
await manual('ct_m1', 'ct_approved', 'APPROVED', { decided: true, account: '123', proof: '/uploads/payments/a.png', notes: 'sudah' });
await manual('ct_m2', 'ct_waiting', 'PENDING');
await manual('ct_m3', 'ct_rejected', 'REJECTED', { decided: true, reason: 'buram' });

// ── Requests ──
const send = async (side, path, { who = 'ct_a', body } = {}) => {
  const response = await fetch(`${bases[side]}/api/customer/${path}`, {
    method: body === undefined ? 'GET' : 'POST',
    headers: { 'content-type': 'application/json', ...(who && { authorization: `Bearer uji-${who}` }) },
    body: body === undefined ? undefined : typeof body === 'string' ? body : JSON.stringify(body),
    signal: AbortSignal.timeout(60_000),
  });
  return { status: response.status, body: await response.json() };
};
const both = async (label, path, status, options, tidy = (x) => x) => {
  const [a, b] = [await send('legacy', path, options), await send('rust', path, options)];
  if (a.status !== status) weak(`${label}: legacy said ${a.status} ${JSON.stringify(a.body).slice(0, 300)}`);
  check(`${label} → ${a.status}`, tidy(a), tidy(b));
};

// Channels.
const methods = async (label, query, status, calls = 0) => {
  await both(label, `payment-methods${query}`, status);
  if (asked.legacy.length !== calls) weak(`${label}: legacy asked ${asked.legacy.length} times, expected ${calls}`);
  const [x, y] = ['legacy', 'rust'].map((side) => asked[side].map(({ sent, ...call }) => {
    if (!sent) return call;
    check(`${label}: tanda tangan ${side}`, sent.signature, createHash('md5').update(`D0001${sent.amount}${sent.datetime}${keys.duitku}`).digest('hex'));
    check(`${label}: waktu Jakarta ${side}`, Math.abs(Date.parse(`${sent.datetime.replace(' ', 'T')}+07:00`) - Date.now()) < 60_000, true);
    return { ...call, sent: { merchant: sent.merchantcode, amount: sent.amount, fields: Object.keys(sent) } };
  }));
  check(`${label}: permintaan`, x, y);
  asked.legacy.length = asked.rust.length = 0;
};
await methods('tanpa gateway', '', 400);
await methods('tanpa nominal', '?gateway=midtrans', 400);
await methods('nominal nol', '?gateway=midtrans&amount=0', 400);
await methods('QRIS sendiri', '?gateway=qris_own&amount=1000', 200);
await methods('belum diatur', '?gateway=duitku&amount=1000', 400);
const config = (provider, columns, values) => seed(`INSERT INTO payment_gateways (id, name, provider, isActive, createdAt, updatedAt${columns}) VALUES ('ct_${provider}', '${provider}', '${provider}', 1, '${old}', '${old}'${values})`);
await config('midtrans', '', '');
await config('xendit', '', '');
await config('duitku', '', '');
await config('tripay', '', '');
await methods('midtrans', '?gateway=midtrans&amount=1000', 200);
await methods('xendit', '?gateway=xendit&amount=1000', 200);
await methods('duitku tanpa kunci', '?gateway=duitku&amount=1000', 400);
await methods('tripay tanpa kunci', '?gateway=tripay&amount=1000', 400);
await seed(`UPDATE payment_gateways SET duitkuMerchantCode = 'D0001', duitkuApiKey = '${keys.duitku}', duitkuEnvironment = 'sandbox' WHERE id = 'ct_duitku'`);
await seed(`UPDATE payment_gateways SET tripayMerchantCode = 'T0001', tripayApiKey = '${keys.tripay}', tripayPrivateKey = '${keys.private}', tripayEnvironment = 'sandbox' WHERE id = 'ct_tripay'`);
await methods('duitku', '?gateway=duitku&amount=25000', 200, 1);
await methods('tripay', '?gateway=tripay&amount=25050', 200, 1);
mode = 'error';
await methods('duitku gagal', '?gateway=duitku&amount=25000', 200, 1);
await methods('tripay gagal', '?gateway=tripay&amount=25000', 500, 1);

// The list.
await both('tanpa token', 'payments', 401, { who: null });
await both('token salah', 'payments', 401, { who: 'nihil' });
await both('daftar', 'payments', 200);
await both('halaman dua', 'payments?page=2&limit=2', 200);
await both('pelanggan lain', 'payments', 200, { who: 'ct_b' });

// A transfer claimed.
const claim = { invoiceId: 'ct_new', amount: '150000.456', method: 'Mandiri', accountName: 'Budi', accountNumber: '', notes: 'tolong cek' };
await both('klaim tanpa token', 'payments', 401, { who: null, body: claim });
await both('klaim kosong', 'payments', 400, { body: {} });
await both('klaim nominal nol', 'payments', 400, { body: { ...claim, amount: 0 } });
await both('klaim tanpa nama', 'payments', 400, { body: { ...claim, accountName: '' } });
await both('klaim tagihan orang lain', 'payments', 404, { body: { ...claim, invoiceId: 'ct_other' } });
const anonymous = ({ status, body }) => {
  const data = body.data && { ...body.data, id: '<id>', createdAt: Math.abs(Date.parse(body.data.createdAt) - Date.now()) < 120_000 ? '<now>' : body.data.createdAt };
  return { status, body: { ...body, ...(data && { data }) } };
};
await both('klaim', 'payments', 200, { body: claim }, anonymous);
await both('klaim angka', 'payments', 200, { body: { invoiceId: 'ct_open', amount: 99000, method: 'DANA', accountName: 'Budi' } }, anonymous);

// The picture of a transfer. The two names differ only by their time.
const folders = { legacy: process.env.LEGACY_UPLOADS, rust: process.env.RUST_UPLOADS };
if (!folders.legacy || !folders.rust) throw new Error('set LEGACY_UPLOADS and RUST_UPLOADS');
const png = Buffer.concat([Buffer.from('89504e470d0a1a0a', 'hex'), randomBytes(64)]);
const upload = async (side, id, { who = 'ct_a', bytes = png, type = 'image/png', name = 'bukti.png', field = 'file' } = {}) => {
  const form = new FormData();
  if (bytes) form.append(field, new Blob([bytes], { type }), name);
  else form.append('lain', 'x');
  const response = await fetch(`${bases[side]}/api/customer/payments/${id}/proof`, { method: 'POST', headers: who ? { authorization: `Bearer uji-${who}` } : {}, body: form, signal: AbortSignal.timeout(60_000) });
  return { status: response.status, body: await response.json() };
};
const uploaded = async (label, status, id, options) => {
  const both_ = [await upload('legacy', id, options), await upload('rust', id, options)];
  if (both_[0].status !== status) weak(`${label}: legacy said ${both_[0].status} ${JSON.stringify(both_[0].body).slice(0, 300)}`);
  const [a, b] = both_.map(({ status: s, body }) => ({ status: s, body: body.data ? { ...body, data: { ...body.data, proofUrl: body.data.proofUrl.replace(/-\d{13}\./, '-<time>.') } } : body }));
  check(`${label} → ${status}`, a, b);
  return both_;
};
await uploaded('unggah tanpa token', 401, 'ct_m2', { who: null });
await uploaded('unggah milik orang lain', 404, 'ct_m2', { who: 'ct_b' });
await uploaded('unggah tanpa berkas', 400, 'ct_m2', { bytes: null });
await uploaded('unggah bukan gambar', 400, 'ct_m2', { type: 'text/plain' });
await uploaded('unggah terlalu besar', 400, 'ct_m2', { bytes: Buffer.concat([png, Buffer.alloc(5 * 1024 * 1024)]) });
const done = await uploaded('unggah', 200, 'ct_m2', {});
await uploaded('unggah ulang yang ditolak', 200, 'ct_m3', {});
for (const [i, side] of ['legacy', 'rust'].entries()) {
  const url = done[i].body.data.proofUrl;
  check(`berkas ${side} sama`, readFileSync(`${folders[side]}${url.replace('/uploads', '')}`).equals(png), true);
}
check('jumlah berkas', readdirSync(`${folders.legacy}/payments`).length, readdirSync(`${folders.rust}/payments`).length);

// Stored addresses carry each side's time.
mask(/(payment-proof-ct_m\d)-\d{13}/g, '$1-<time>');

const T = ['manual_payments', 'notifications', 'invoices', 'payments'];
await compareTables(T, { unordered: T, stampedTwice: ['manual_payments'] });

// ── Meant to differ ──
const page = Buffer.from('<html><script>alert(1)</script></html>');
const fake = { bytes: page, type: 'image/png', name: 'bukti.html' };
const [a, b] = [await upload('legacy', 'ct_m2', fake), await upload('rust', 'ct_m2', fake)];
check('halaman mengaku gambar: Node menyimpannya', [a.status, a.body.data?.proofUrl.endsWith('.html')], [200, true]);
check('halaman mengaku gambar: Rust menolak', b.status, 400);
const [c, d] = [await upload('legacy', 'ct_m1'), await upload('rust', 'ct_m1')];
check('sudah disetujui: Node menerima', c.status, 200);
check('sudah disetujui: Rust menolak', d.status, 400);
const states = await read(`SELECT CAST(status AS CHAR) AS status FROM manual_payments WHERE id = 'ct_m1'`);
check('sudah disetujui: status', [states.legacy[0].status, states.rust[0].status], ['PENDING', 'APPROVED']);
await finish();
