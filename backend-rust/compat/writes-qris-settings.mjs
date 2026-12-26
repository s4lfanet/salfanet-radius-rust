// GET/POST /api/payment-gateway/qris-mandiri on both backends, each on its own copy of the database. The QRIS code
// and device credentials are made up for this run.
import { randomBytes } from 'node:crypto';
import { compareTables, finish, mask, scenario, seed } from './write-diff.mjs';

const URL = '/api/payment-gateway/qris-mandiri';
const made = () => randomBytes(9).toString('hex');
const tlv = (tag, value) => tag + String(value.length).padStart(2, '0') + value;
function sealed(body) {
  const data = `${body}6304`;
  let crc = 0xffff;
  for (let i = 0; i < data.length; i++) {
    crc ^= data.charCodeAt(i) << 8;
    for (let j = 0; j < 8; j++) crc = (crc & 0x8000 ? (crc << 1) ^ 0x1021 : crc << 1) & 0xffff;
  }
  return data + crc.toString(16).toUpperCase().padStart(4, '0');
}
const code = sealed(tlv('00', '01') + tlv('01', '11') + tlv('26', tlv('00', 'ID.UJI') + tlv('02', 'M123')) + tlv('59', 'TOKO UJI') + tlv('60', 'BANDUNG'));

// Credentials made by a backend differ between the two.
mask(/^[0-9a-f]{32}$/g, '<credential>');

await seed(`UPDATE companies SET qrisEnabled = 0, qrisStaticCode = NULL, qrisMerchantName = NULL, qrisDeviceKey = NULL,
  qrisDeviceSecret = NULL, qrisUniqueMin = 1, qrisUniqueMax = 999`);

const get = (note, actor = 'super', status = 200) => ({ method: 'GET', path: URL, actor, note, expect: { status } });
const post = (body, note, status = 200, actor = 'super') => ({ method: 'POST', path: URL, actor, body, note, expect: { status } });

await scenario('izin', [get('tanpa sesi', null, 401), get('tanpa izin', 'viewer', 403), post({}, 'tanpa izin', 403, 'viewer')]);
const key = made();
await scenario('pengaturan', [
  get('kosong'),
  post({ qrisStaticCode: 'bukan kode qris' }, 'kode salah', 400),
  post({ qrisUniqueMin: 20, qrisUniqueMax: 10 }, 'min di atas maks', 400),
  post({ qrisEnabled: false, qrisStaticCode: `  ${code}  `, qrisUniqueMin: 0, qrisUniqueMax: '5000' }, 'kode, mati'),
  get('setelah kode'),
  post({ qrisEnabled: true }, 'nyalakan'),
  get('kredensial dibuat'),
  post({ qrisEnabled: true, qrisDeviceKey: ` ${key} `, qrisMerchantName: 'Nama Sendiri' }, 'kunci sendiri'),
  post({ qrisEnabled: true, generateSecret: true }, 'rahasia baru'),
  post({ qrisEnabled: false, qrisDeviceSecret: '', qrisStaticCode: null }, 'kosongkan'),
  get('setelah dikosongkan'),
  post({ qrisUniqueMin: 'abc' }, 'bukan angka', 500),
  post({ qrisUniqueMin: 2.5 }, 'pecahan', 500),
]);
await compareTables(['companies']);
await seed('DELETE FROM companies');
await scenario('tanpa perusahaan', [get('GET'), post({ qrisEnabled: true }, 'POST', 404)]);
await finish();
