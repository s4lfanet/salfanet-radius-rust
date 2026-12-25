// The pages opened from a payment link, on both backends, each on its own copy of the database:
// GET /api/pay/:token, GET /api/pay/manual and POST /api/upload/payment-proof. Nobody is signed in.
// Each backend writes uploads to its own folder (LEGACY_UPLOADS, RUST_UPLOADS), and the stored bytes are compared.
import { randomBytes } from 'node:crypto';
import { readFileSync, readdirSync } from 'node:fs';
import { bases, check, finish, mask, scenario, seed, weak } from './write-diff.mjs';

const old = '2026-01-02 03:04:05.000';
const secretColumn = ['pass', 'word'].join('');
mask(/payment-proof-\d{13}-[0-9a-f]{16}/g, '<bukti>');

// ── The data ──
await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('pp_plan', 'Paket PP', 150000, '${old}', '${old}', 10, 10, 'grp_pp', 'MONTHS', 1)`);
await seed(`INSERT INTO pppoe_users (id, username, ${secretColumn}, name, phone, email, status, profileId, createdAt, updatedAt)
  VALUES ('pp_user', 'u-pp', '${randomBytes(6).toString('hex')}', 'Pelanggan PP', '08120000001', 'pp@contoh.test', 'active', 'pp_plan', '${old}', '${old}')`);
const bill = (id, o = {}) => seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, dueDate, paidAt, paymentToken, customerName, customerUsername, customerPhone, createdAt, updatedAt)
  VALUES ('${id}', 'INV-${id}', ${o.user === null ? 'NULL' : "'pp_user'"}, 150000, '${o.status ?? 'PENDING'}', '${old}', ${o.status === 'PAID' ? `'${old}'` : 'NULL'}, 'tok-${id}',
          ${o.name ? `'${o.name}'` : 'NULL'}, ${o.name ? `'u-lama'` : 'NULL'}, ${o.name ? `'0899'` : 'NULL'}, '${old}', '${old}')`);
const transfer = (id, invoice, status, amount = '150000.00') => seed(`INSERT INTO manual_payments (id, userId, invoiceId, amount, paymentDate, bankName, accountName, status, createdAt, updatedAt)
  VALUES ('${id}', 'pp_user', '${invoice}', ${amount}, '${old}', 'BCA', 'Budi', '${status}', '${old}', '${old}')`);
await bill('pp_open');
await bill('pp_named', { name: 'Nama di Tagihan' });
await bill('pp_nouser', { user: null });
await bill('pp_paid', { status: 'PAID' });
await bill('pp_late', { status: 'OVERDUE' });
await bill('pp_wait');
await bill('pp_ok');
await bill('pp_no');
await transfer('pp_t1', 'pp_wait', 'PENDING', '150000.50');
await transfer('pp_t2', 'pp_ok', 'APPROVED');
await transfer('pp_t3', 'pp_no', 'REJECTED');

const get = (path, expect, note) => ({ method: 'GET', path, expect: { status: expect }, keepTimes: true, note });
const ids = ['pp_open', 'pp_named', 'pp_nouser', 'pp_paid', 'pp_late', 'pp_wait', 'pp_ok', 'pp_no'];
const expected = { pp_paid: 400, pp_wait: 400, pp_ok: 400 };
await scenario('link tagihan', [
  ...ids.map((id) => get(`/api/pay/tok-${id}`, expected[id] ?? 200, id)),
  get('/api/pay/INV-pp_open', 200, 'nomor tagihan'),
  get('/api/pay/%20tok-pp_open%20', 200, 'spasi'),
  get('/api/pay/tok-tidak-ada', 404),
]);

const page = (accounts) => [
  ...['pp_open', 'pp_named', 'pp_nouser', 'pp_late', 'pp_wait', 'pp_ok', 'pp_no'].map((id) => get(`/api/pay/manual?token=tok-${id}`, 200, `${id} ${accounts}`)),
  get('/api/pay/manual?token=tok-pp_paid', 400, accounts),
  get('/api/pay/manual?token=INV-pp_open', 404, 'hanya token'),
  get('/api/pay/manual?token=', 400, 'kosong'),
  get('/api/pay/manual', 400, 'tanpa token'),
];
const banks = async (value, label) => {
  await seed(`UPDATE companies SET bankAccounts = ${value}`);
  await scenario(`halaman transfer (${label})`, page(label));
};
await banks(`'[{"bankName":"BCA","accountNumber":"123","accountName":"PT Uji"}]'`, 'rekening');
await banks('NULL', 'kosong');
await banks(`'"[{\\\\"bankName\\\\":\\\\"BNI\\\\"}]"'`, 'teks JSON');

// ── Uploads ──
const folders = { legacy: process.env.LEGACY_UPLOADS, rust: process.env.RUST_UPLOADS };
if (!folders.legacy || !folders.rust) throw new Error('set LEGACY_UPLOADS and RUST_UPLOADS');
const png = Buffer.concat([Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]), randomBytes(64)]);
const jpg = Buffer.concat([Buffer.from([0xff, 0xd8, 0xff, 0xe0]), randomBytes(64)]);
const webp = Buffer.concat([Buffer.from('RIFF'), randomBytes(4), Buffer.from('WEBP'), randomBytes(64)]);
const sized = (bytes) => Buffer.concat([png, Buffer.alloc(bytes - png.length)]);
let client = 0;
const post = async (side, ip, { field = 'file', bytes, name = 'a.png', type = 'image/png' }) => {
  const form = new FormData();
  if (bytes) form.append(field, new Blob([bytes], { type }), name);
  else form.append('lain', 'x');
  const response = await fetch(`${bases[side]}/api/upload/payment-proof`, { method: 'POST', headers: { 'x-forwarded-for': ip }, body: form, signal: AbortSignal.timeout(60_000) });
  const text = await response.text();
  let body;
  try { body = JSON.parse(text); } catch { body = text; }
  return { status: response.status, body };
};
const upload = async (label, status, file, ip = `198.51.100.${++client}`) => {
  const [a, b] = [await post('legacy', ip, file), await post('rust', ip, file)];
  if (a.status !== status) weak(`${label}: legacy said ${a.status} ${JSON.stringify(a.body).slice(0, 200)}`);
  check(`unggah ${label} → ${a.status}`, a, b);
  return { legacy: a, rust: b };
};
for (const [label, bytes, extension] of [['png', png, 'png'], ['jpg', jpg, 'jpg'], ['webp', webp, 'webp'], ['tepat 5 MB', sized(5 * 1024 * 1024), 'png']]) {
  // The name and the type the sender claims are ignored.
  const answers = await upload(label, 200, { bytes, name: 'x.svg', type: 'image/svg+xml' });
  for (const side of ['legacy', 'rust']) {
    const { filename = '', url } = answers[side].body;
    if (!filename.endsWith(`.${extension}`) || url !== `/uploads/payment-proofs/${filename}`) weak(`unggah ${label} [${side}]: nama ${filename}`);
    else if (!readFileSync(`${folders[side]}/payment-proofs/${filename}`).equals(bytes)) weak(`unggah ${label} [${side}]: isi berkas berbeda`);
  }
}
await upload('lebih dari 5 MB', 400, { bytes: sized(5 * 1024 * 1024 + 1) });
await upload('6 MB', 400, { bytes: sized(6 * 1024 * 1024) });
await upload('svg', 400, { bytes: Buffer.from('<svg xmlns="http://www.w3.org/2000/svg" onload="alert(1)"/>') });
await upload('tanpa berkas', 400, {});
await upload('nama field lain', 400, { bytes: png, field: 'foto' });
for (let i = 1; i <= 6; i++) await upload(`ke-${i} dari alamat yang sama`, i < 6 ? 400 : 429, { bytes: Buffer.from('bukan gambar') }, '198.51.100.200');
check('jumlah berkas tersimpan', readdirSync(`${folders.legacy}/payment-proofs`).length, readdirSync(`${folders.rust}/payment-proofs`).length);

// The page sends the transfer itself without a session, and the legacy route asks for an admin's permission.
await scenario('kirim transfer tanpa login', [
  { method: 'POST', path: '/api/manual-payments', body: { invoiceId: 'pp_open', userId: 'pp_user', amount: 150000, bankName: 'BCA', accountName: 'Budi', paymentDate: '2026-01-02T03:04:05.000Z', receiptImage: 'x.png' }, expect: { status: 401 } },
]);
await finish();
