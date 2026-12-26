// /api/whatsapp/webhook on both backends, each on its own copy of the database: what a gateway sends and the
// whatsapp_history rows it leaves. Nothing is sent anywhere.
import { compareTables, finish, mask, scenario, seed } from './write-diff.mjs';

mask(/\bin_\d{13}_[a-z0-9]+/g, '<incoming>');
const PATH = '/api/whatsapp/webhook';
await seed(`CREATE TABLE waw_kept_history AS SELECT * FROM whatsapp_history`);
await seed(`DELETE FROM whatsapp_history`);
const post = (note, body) => ({ method: 'POST', path: PATH, body, note, expect: { status: 200, received: true } });
const get = (query, note) => ({ method: 'GET', path: `${PATH}${query}`, note, expect: { status: 200 } });

await scenario('webhook: verifikasi', [
  get('', 'tanpa challenge'),
  get('?challenge=abc123', 'challenge'),
  get('?hub.challenge=%C3%A9+x', 'hub.challenge'),
  get('?challenge=&hub.challenge=z', 'challenge kosong'),
]);
await scenario('webhook: pesan', [
  post('kirimi', { user_code: 'u', from: '628111', message: 'halo é "q"', extra: { n: 1.5, list: [true, null] } }),
  post('kirimi sender dan text', { device_id: 'd', sender: '628112', text: 'teks' }),
  post('kirimi tanpa pengirim', { user_code: 'u', message: 'x' }),
  post('wablas', { deviceId: 'd', phone: '628113', message: 'dari wablas' }),
  post('wablas tanpa nomor', { pushName: 'Budi', message: 'x' }),
  post('fonnte', { device: 'd', sender: '628114' }),
  post('waha', { session: 'default', payload: { from: '628115@c.us', body: 'dari waha' } }),
  post('waha id', { session: 'default', payload: { id: { remote: '628116@c.us' } } }),
  post('pengirim angka', { device: 'd', sender: 628117, message: 'x' }),
  post('pesan angka', { device: 'd', sender: '628118', message: 5 }),
  post('bentuk lain', { halo: 1 }),
  post('daftar', [1, 2]),
  post('null', 'null'),
  post('JSON rusak', '{'),
]);
await compareTables(['whatsapp_history'], { unordered: ['whatsapp_history'] });

await seed(`DELETE FROM whatsapp_history`);
await seed(`INSERT INTO whatsapp_history SELECT * FROM waw_kept_history`);
await seed(`DROP TABLE waw_kept_history`);
await finish();
