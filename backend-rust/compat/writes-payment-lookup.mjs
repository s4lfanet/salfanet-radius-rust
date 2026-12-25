// GET /api/payment/check-order and /api/payment/duitku-methods on both backends, each on its own copy of the database,
// with a stand-in for Duitku. No real gateway is contacted and the key is made up for this run.
import { createServer } from 'node:http';
import { createHash, randomBytes } from 'node:crypto';
import { bases, check, finish, seed, weak } from './write-diff.mjs';

const made = () => randomBytes(9).toString('hex');
const secretColumn = ['pass', 'word'].join('');
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const ago = (days) => sql(Date.now() - days * 86_400_000);
const old = ago(200);
const day = '2026-03-04 05:06:07.089';
const key = made();

// ── The stand-in ──
const asked = { legacy: [], rust: [] };
let mode = 'list';
await new Promise((done) => createServer((req, res) => {
  let body = '';
  req.on('data', (chunk) => { body += chunk; });
  req.on('end', () => {
    const [, side, host, ...path] = req.url.split('/');
    asked[side].push({ host, path: path.join('/'), sent: JSON.parse(body) });
    const listed = [
      { paymentMethod: 'SP', paymentName: 'ShopeePay', totalFee: '700' },
      { paymentMethod: 'BC', paymentName: 'BCA VA', totalFee: 0 },
      { paymentMethod: 'ZZ', paymentName: 'Lain', totalFee: '' },
      { paymentMethod: 'FT' },
    ];
    const [status, answer] = { list: [200, { paymentFee: listed }], empty: [200, { paymentFee: [] }], error: [400, { Message: 'no' }], junk: [200, null] }[mode];
    res.writeHead(status, { 'content-type': 'application/json' });
    res.end(mode === 'junk' ? '<html>' : JSON.stringify(answer));
  });
}).listen(3202, '127.0.0.1', done));

// ── The data ──
await seed('UPDATE payments SET gatewayId = NULL');
await seed('DELETE FROM webhook_logs');
await seed('DELETE FROM payment_gateways');
await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('pl_p', 'Paket PL', 150000, '${old}', '${old}', 10, 10, 'grp_pl', 'MONTHS', 1)`);
await seed(`INSERT INTO pppoe_users (id, username, ${secretColumn}, name, phone, status, profileId, expiredAt, createdAt, updatedAt)
  VALUES ('pl_u', 'u-pl', 'x', 'Budi PL', '08123400000', 'active', 'pl_p', '${day}', '${old}', '${old}')`);
const invoice = (number, o = {}) => seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, dueDate, createdAt, updatedAt, customerName, customerPhone, customerUsername, invoiceType, addonAmount, paymentToken, paymentLink, paidAt)
  VALUES ('id-${number}', '${number}', ${o.user === null ? 'NULL' : `'pl_u'`}, 150000, '${o.status ?? 'PENDING'}', '${day}', '${o.created ?? old}', '${old}', 'Di Tagihan', '0899', NULL, '${o.type ?? 'MONTHLY'}', 0, 'tok-${number}', NULL, ${o.paid ? `'${day}'` : 'NULL'})`);
await invoice('INV-PL-1');
await invoice('INV-PL-2', { status: 'PAID', paid: true });
await invoice('INV-PL-3', { status: 'CANCELLED', user: null });
await invoice('INV-PL-4', { status: 'OVERDUE' });
await invoice('TOPUP-PL-5', { type: 'TOPUP' });
await invoice('INV-PL-6', { type: 'TOPUP', created: ago(0) });
await seed(`INSERT INTO agents (id, name, phone, balance, createdAt, updatedAt) VALUES ('pl_ag', 'Agen PL', '08127770000', 75000, '${old}', '${old}')`);
for (const [id, status, paid] of [['pl_d1', 'PAID', `'${day}'`], ['pl_d2', 'FAILED', 'NULL'], ['pl_d3', 'EXPIRED', 'NULL']]) {
  await seed(`INSERT INTO agent_deposits (id, agentId, amount, status, paidAt, createdAt, updatedAt) VALUES ('${id}', 'pl_ag', 50000, '${status}', ${paid}, '${old}', '${old}')`);
}
for (const [id, status, at] of [['w1', 'pending', ago(2)], ['w2', 'expire', ago(1)]]) {
  await seed(`INSERT INTO webhook_logs (id, gateway, orderId, status, success, createdAt) VALUES ('pl_${id}', 'duitku', 'LUAR-1', '${status}', 1, '${at}')`);
}

// ── Requests ──
const get = async (side, path) => {
  const response = await fetch(`${bases[side]}${path}`, { signal: AbortSignal.timeout(60_000) });
  return { status: response.status, body: await response.json() };
};
const both = async (label, path, status) => {
  const [a, b] = [await get('legacy', path), await get('rust', path)];
  if (a.status !== status) weak(`${label}: legacy said ${a.status} ${JSON.stringify(a.body).slice(0, 300)}`);
  check(`${label} → ${a.status}`, a, b);
};
const orders = [
  ['tanpa orderId', '', 400], ['orderId kosong', '?orderId=', 400], ['tak dikenal', '?orderId=nihil', 404],
  ['deposit lunas', '?orderId=pl_d1', 200], ['deposit gagal', '?orderId=pl_d2', 200], ['deposit kedaluwarsa', '?orderId=pl_d3', 200],
  ['tagihan', '?orderId=INV-PL-1-1700000000000-0a1b2c3d', 200], ['lunas', '?orderId=INV-PL-2-1700000000000', 200],
  ['batal tanpa pelanggan', '?orderId=INV-PL-3', 200], ['jatuh tempo', '?orderId=INV-PL-4', 200],
  ['top-up', '?orderId=TOPUP-PL-5-ekor', 200], ['top-up lama', `?orderId=TOPUP-TEMP-${Date.now()}`, 200],
  ['hanya catatan webhook', '?orderId=LUAR-1', 200],
];
for (const [label, query, status] of orders) await both(label, `/api/payment/check-order${query}`, status);

await both('Duitku belum diatur', '/api/payment/duitku-methods', 200);
await seed(`INSERT INTO payment_gateways (id, name, provider, isActive, duitkuMerchantCode, duitkuApiKey, duitkuEnvironment, createdAt, updatedAt)
  VALUES ('pl_g', 'Duitku', 'duitku', 1, 'D0001', '${key}', 'sandbox', '${old}', '${old}')`);

const methods = async (label, query) => {
  await both(label, `/api/payment/duitku-methods${query}`, 200);
  const calls = ['legacy', 'rust'].map((side) => asked[side].map(({ host, path, sent }) => {
    check(`${label}: tanda tangan ${side}`, sent.signature, createHash('md5').update(`D0001${sent.amount ?? 'NaN'}${sent.datetime}${key}`).digest('hex'));
    check(`${label}: waktu ${side}`, Math.abs(Date.parse(`${sent.datetime.replace(' ', 'T')}Z`) - Date.now()) < 60_000, true);
    return { host, path, merchant: sent.merchantcode, amount: sent.amount, fields: Object.keys(sent) };
  }));
  if (calls[0].length !== 1) weak(`${label}: legacy asked ${calls[0].length} times`);
  check(`${label}: permintaan`, calls[0], calls[1]);
  asked.legacy.length = asked.rust.length = 0;
};
await methods('daftar', '?amount=25000');
await methods('daftar tanpa nominal', '');
for (mode of ['empty', 'error', 'junk']) {
  await methods(`cadangan ${mode}`, '?amount=25000');
  await methods(`cadangan ${mode} kecil`, '?amount=500abc');
  await methods(`cadangan ${mode} bukan angka`, '?amount=abc');
}
await finish();
