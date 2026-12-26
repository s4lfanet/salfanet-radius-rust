// GET /api/payment/qris-status on both backends. The QR images are drawn by different libraries, so their bytes are
// not compared: both must be a 320-pixel PNG.
import { bases, check, finish, scenario, seed, weak } from './write-diff.mjs';

const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const DAY = 86_400_000;
const URL = '/api/payment/qris-status';
await seed('DELETE FROM qris_pending');
const row = (id, o = {}) => seed(`INSERT INTO qris_pending (id, invoiceId, orderId, baseAmount, uniqueAmount, qrString, status, sourceApp, expiresAt, paidAt, createdAt, updatedAt)
  VALUES ('${id}', ${o.invoice ? `'${o.invoice}'` : 'NULL'}, '${id}-order', 150000, 150123, '00020101021226180204ID125802ID5904Toko6304ABCD', '${o.status ?? 'pending'}',
  ${o.status === 'paid' ? `'uji'` : 'NULL'}, '${sql(Date.now() + (o.expired ? -DAY : DAY))}', ${o.status === 'paid' ? `'2026-03-01 05:06:07.089'` : 'NULL'}, '${o.created ?? '2026-03-01 00:00:00.000'}', '2026-03-01 00:00:00.000')`);
await row('qs_wait', { invoice: 'inv_a' });
await row('qs_old', { expired: true, invoice: 'inv_b', created: '2026-02-01 00:00:00.000' });
await row('qs_new', { status: 'paid', invoice: 'inv_b', created: '2026-02-02 00:00:00.000' });
await row('qs_late', { expired: true });
await row('qs_done', { status: 'paid', expired: true });

const get = (query, status = 200) => ({ method: 'GET', path: `${URL}${query}`, actor: null, expect: { status }, drop: ['qrImage'], keepTimes: true, future: ['expiresAt'] });
await scenario('status', [
  get('', 400),
  get('?orderId=&invoiceId=', 400),
  get('?orderId=tidak-ada', 404),
  get('?orderId=qs_wait-order'),
  get('?orderId=qs_late-order'),
  get('?orderId=qs_done-order'),
  get('?invoiceId=inv_a'),
  get('?invoiceId=inv_b'),
]);
for (const [order, drawn] of [['qs_wait', true], ['qs_late', false]]) {
  const shape = {};
  for (const side of ['legacy', 'rust']) {
    const { qrImage } = await (await fetch(`${bases[side]}${URL}?orderId=${order}-order`)).json();
    const png = qrImage ? Buffer.from(qrImage.split(',')[1], 'base64') : null;
    shape[side] = png ? [qrImage.slice(0, 22), png.readUInt32BE(16), png.readUInt32BE(20)] : null;
  }
  if (Boolean(shape.legacy) !== drawn) weak(`gambar ${order}: legacy ${JSON.stringify(shape.legacy)}`);
  check(`gambar ${order}`, shape.legacy, shape.rust);
}
await finish();
