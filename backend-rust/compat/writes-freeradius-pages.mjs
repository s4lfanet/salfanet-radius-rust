// The FreeRADIUS menu (configuration editor, server log, radtest, radcheck, authentication log) on both backends, with
// stand-ins for radtest and freeradius. The configuration and log files are the same two paths the legacy code names,
// shared by both sides. Compared: the answers, radtest's arguments and radcheck afterwards.
import { randomBytes } from 'node:crypto';
import { readFileSync, unlinkSync, writeFileSync } from 'node:fs';
import { check, compareTables, finish, scenario, seed, weak } from './write-diff.mjs';

// Made for this run; both sides get the same text.
const made = randomBytes(9).toString('hex');

const LOG = '/var/log/freeradius/radius.log';
writeFileSync(LOG, Array.from({ length: 60 }, (_, i) => `Thu Jan  1 00:00:00 2026 : Info: baris ${i + 1}`).join('\n') + '\n');

const get = (path, note, expect = { status: 200, success: true }, extra = {}) => ({ method: 'GET', path, actor: 'super', note, expect, ...extra });
const post = (path, body, note, expect = { status: 200, success: true }) => ({ method: 'POST', path, body, actor: 'super', note, expect });
const CONFIG = '/api/freeradius/config';

await scenario('menu freeradius: tanpa sesi', [
  ['GET', `${CONFIG}/list`], ['POST', `${CONFIG}/read`], ['POST', `${CONFIG}/save`], ['GET', '/api/freeradius/logs'],
  ['POST', '/api/freeradius/radtest'], ['GET', '/api/freeradius/radcheck'], ['POST', '/api/freeradius/radcheck'],
  ['DELETE', '/api/freeradius/radcheck?id=1'], ['GET', '/api/freeradius/auth-log'],
].map(([method, path]) => ({ method, path, ...(method === 'POST' ? { body: {} } : {}), note: 'anonim', expect: { status: 401 } })));

const read = (filename, note, expect) => post(`${CONFIG}/read`, { filename }, note, expect);
const save = (filename, content, note, expect) => post(`${CONFIG}/save`, { filename, content }, note, expect);
const denied = { status: 403, success: false };
await scenario('konfigurasi', [
  get(`${CONFIG}/list`, 'daftar'),
  read('users', 'berkas utama'),
  read('sites-enabled/default', 'tautan'),
  read('../users', 'naik folder'),
  read('tidak-ada.conf', 'tidak ada', { status: 404, success: false }),
  read('certs/server.key', 'folder lain', denied),
  read('/etc/hostname', 'jalur mutlak', denied),
  read('', 'kosong', { status: 400, success: false }),
  post(`${CONFIG}/save`, { content: 'x' }, 'tanpa nama', { status: 400, success: false }),
  post(`${CONFIG}/save`, { filename: 'users', content: 5 }, 'isi bukan teks', { status: 400, success: false }),
  save('certs/server.key', 'x', 'folder lain', denied),
  save('users', 'bob Auth-Type := Accept\n', 'simpan'),
  read('users', 'sesudah simpan'),
  save('users', 'BROKEN\n', 'ditolak pemeriksaan', { status: 400, success: false }),
  read('users', 'isi dikembalikan'),
]);

await scenario('log server', [
  get('/api/freeradius/logs', 'bawaan'),
  get('/api/freeradius/logs?lines=3', 'tiga baris'),
  get('/api/freeradius/logs?lines=0', 'nol'),
  get('/api/freeradius/logs?lines=abc', 'bukan angka'),
]);
unlinkSync(LOG);
await scenario('log server: berkas tidak ada', [get('/api/freeradius/logs', 'hilang', { status: 404, success: false })]);

// `duration` is how long the program took.
const radtest = (body, note, expect) => ({ ...post('/api/freeradius/radtest', body, note, expect), ignore: ['duration'] });
const bad = { status: 400, success: false };
await scenario('radtest', [
  radtest({ username: 'benar', password: made }, 'diterima', { status: 200, 'result.responseType': 'Access-Accept' }),
  radtest({ username: 'salah', password: made, nasIP: 'nas.local', nasPort: '1813', secret: made }, 'ditolak', { status: 200, 'result.responseType': 'Access-Reject' }),
  radtest({ username: 'benar' }, 'tanpa sandi', bad),
  radtest({ username: 'benar', password: made, nasIP: 'a b' }, 'nas salah', bad),
  radtest({ username: 'benar', password: made, nasPort: 70000 }, 'port salah', bad),
]);
const args = (side) => readFileSync(`${process.env.FR_STATES}/${side}.radtest`, 'utf8').trim().split('\n');
check('argumen radtest', args('legacy'), args('rust'));
if (args('legacy').length !== 2) weak(`legacy ran radtest ${args('legacy').length} times`);

const entry = (username) => ({ username, attribute: 'Cleartext-Password', op: ':=', value: made });
await scenario('radcheck', [
  post('/api/freeradius/radcheck', entry('rc-satu'), 'tambah'),
  post('/api/freeradius/radcheck', entry('rc-dua'), 'tambah kedua'),
  get('/api/freeradius/radcheck?search=rc-', 'cari'),
  get('/api/freeradius/radcheck?search=rc-&limit=1&page=2', 'halaman dua'),
  { ...get('/api/freeradius/radcheck', 'tanpa hapus id', { status: 500, success: false }), method: 'DELETE' },
]);
await compareTables(['radcheck'], { unordered: ['radcheck'] });

const auth = (user, reply, at) => seed(`INSERT INTO radpostauth (username, pass, reply, authdate) VALUES ('${user}', '', '${reply}', ${at})`);
await auth('log-satu', 'Access-Accept', "'2026-01-05 10:00:00'");
await auth('log-dua', 'Access-Reject', "'2026-01-06 11:30:00'");
await auth('log-tiga', 'Access-Accept', 'DATE_ADD(CURDATE(), INTERVAL 23 HOUR)');
const log = (query, note) => get(`/api/freeradius/auth-log${query}`, note, undefined, { future: ['authdate'], keepTimes: true });
await scenario('log autentikasi', [
  log('?search=log-', 'semua'),
  log('?search=log-&reply=accept', 'diterima'),
  log('?search=log-&reply=reject', 'ditolak'),
  log('?search=log-&limit=1&offset=1', 'halaman'),
]);
await finish();
