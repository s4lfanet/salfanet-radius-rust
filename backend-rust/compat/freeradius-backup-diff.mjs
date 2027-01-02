// Backups of the FreeRADIUS configuration on both backends, each with its own configuration and archive folder
// under FRB_ROOT, and stand-ins for freeradius and systemctl.
import { execFileSync } from 'node:child_process';
import { existsSync, lstatSync, mkdirSync, readFileSync, readlinkSync, readdirSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { check, finish, mask, scenario, weak } from './write-diff.mjs';

const root = process.env.FRB_ROOT;
const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const sides = { legacy: 'http://127.0.0.1:3101', rust: 'http://127.0.0.1:3102' };
const config = (side) => join(root, side, '3.0');
mask(/\d{8}-\d{6}/g, 'stamp');
mask(/Waktu: [^\n]*/g, 'Waktu');
mask(/Ukuran: [\d.]+ KB/g, 'Ukuran');
mask(/frb\/(legacy|rust)\//g, 'frb/side/');
mask(/frb\/(legacy|rust)$/gm, 'frb/side');

const put = (side, file, text) => {
  const path = join(config(side), file);
  mkdirSync(join(path, '..'), { recursive: true });
  writeFileSync(path, text);
};
// The values only tell the two servers apart.
const sql = (owner) => `sql {\n${['server', 'login', 'password', 'radius_db'].map((key) => `\t${key} = "${owner}-${key}"`).join('\n')}\n}\n`;
for (const side of Object.keys(sides)) {
  put(side, 'clients.conf', 'client lokal {}\n');
  put(side, 'users', '# users\n');
  put(side, 'mods-available/sql', sql('sini'));
  put(side, 'sites-available/default', 'server default {}\n');
  put(side, 'policy.d/filter', 'policy {}\n');
  mkdirSync(join(config(side), 'mods-enabled'), { recursive: true });
  symlinkSync('../mods-available/sql', join(config(side), 'mods-enabled/sql'));
}

const path = '/api/admin/system/freeradius-backup';
const step = (note, method, suffix, status, actor = 'super', extra = {}) => ({ method, path: path + suffix, actor, note, expect: { status }, ignore: ['size'], ...extra });
await scenario('backup: akses', [
  step('tanpa sesi', 'GET', '', 401, null), step('tanpa sesi buat', 'POST', '', 401, null), step('viewer buat', 'POST', '', 403, 'viewer'),
  step('viewer unduh', 'GET', '/download?file=a.tar.gz', 403, 'viewer'), step('viewer restore', 'POST', '/restore', 403, 'viewer', { body: {} }),
  step('nama salah', 'GET', '/download?file=..%2Fa.tar.gz', 400), step('tidak ada', 'GET', '/download?file=a.tar.gz', 404),
  step('restore tanpa nama', 'POST', '/restore', 400, 'super', { body: {} }),
  step('restore tidak ada', 'POST', '/restore', 400, 'super', { body: { file: 'a.tar.gz' } }),
]);
await scenario('backup: buat', [step('buat', 'POST', '', 200), step('daftar', 'GET', '', 200)]);

// Upload, download and restore name files by the time they were made, so each side gets its own.
const call = async (side, method, suffix, { body, form, actor = 'super' } = {}) => {
  const headers = { cookie: `next-auth.session-token=${fixtures.tokens.admin[actor]}` };
  if (body) headers['content-type'] = 'application/json';
  const response = await fetch(sides[side] + path + suffix, { method, headers, body: form ?? (body && JSON.stringify(body)) });
  const bytes = Buffer.from(await response.arrayBuffer());
  let json = null;
  try { json = JSON.parse(bytes); } catch { /* a download */ }
  return { status: response.status, json, bytes, headers: response.headers };
};
const plain = (side, value) => JSON.parse(JSON.stringify(value)
  .replace(/\d{8}-\d{6}/g, 'stamp')
  .replaceAll(join(root, side), 'folder'));
const both = async (label, work) => {
  const result = {};
  for (const side of Object.keys(sides)) result[side] = plain(side, await work(side));
  check(label, result.legacy, result.rust);
  return result.legacy;
};
const archive = (name, files) => {
  const from = join(root, 'make', name, '3.0');
  rmSync(join(root, 'make', name), { recursive: true, force: true });
  for (const [file, text] of Object.entries(files)) {
    mkdirSync(join(from, file, '..'), { recursive: true });
    writeFileSync(join(from, file), text);
  }
  const target = join(root, 'make', `${name}.tar.gz`);
  execFileSync('tar', ['-czf', target, '-C', join(from, '..'), '3.0']);
  return readFileSync(target);
};
const upload = async (side, name, bytes) => {
  const form = new FormData();
  form.set('file', new Blob([bytes]), name);
  return call(side, 'POST', '/upload', { form });
};
const answer = ({ status, json }) => ({ status, json });

const good = archive('good', { 'clients.conf': 'client lain {}\n', 'mods-available/sql': sql('asing'), 'policy.d/filter': 'policy { baru }\n' });
const broken = archive('broken', { 'clients.conf': 'BROKEN\n', 'policy.d/filter': 'policy { rusak }\n' });
const other = archive('other', { 'readme': 'x' });
await both('unggah bukan tar', async (side) => answer(await upload(side, 'teks.tar.gz', Buffer.from('bukan arsip'))));
await both('unggah tanpa clients.conf', async (side) => answer(await upload(side, 'lain.tar.gz', other)));
await both('unggah salah ekstensi', async (side) => answer(await upload(side, 'good.zip', good)));
await both('unggah kosong', async (side) => answer(await upload(side, 'kosong.tar.gz', Buffer.alloc(0))));
const saved = {};
for (const side of Object.keys(sides)) saved[side] = { good: (await upload(side, 'dari server lain.tar.gz', good)).json.savedAs, broken: (await upload(side, 'rusak.tar.gz', broken)).json.savedAs };
check('nama tersimpan', plain('legacy', saved.legacy), plain('rust', saved.rust));
await both('unduh', async (side) => {
  const got = await call(side, 'GET', `/download?file=${saved[side].good}`);
  return [got.status, got.bytes.equals(good), got.headers.get('content-type'), got.headers.get('content-disposition'), got.headers.get('content-length')];
});

const state = (side) => ['clients.conf', 'mods-available/sql', 'mods-enabled/sql', 'policy.d/filter', 'sites-available/default', 'users'].map((file) => {
  const target = join(config(side), file);
  if (!existsSync(target)) return [file, null];
  return [file, lstatSync(target).isSymbolicLink() ? `-> ${readlinkSync(target)}` : readFileSync(target, 'utf8')];
});
const restored = await both('restore ditolak', async (side) => answer(await call(side, 'POST', '/restore', { body: { file: saved[side].broken } })));
if (restored.status !== 400) weak('legacy accepted the broken configuration');
await both('isi sesudah ditolak', async (side) => state(side));
const ok = await both('restore', async (side) => answer(await call(side, 'POST', '/restore', { body: { file: saved[side].good } })));
if (ok.status !== 200) weak('legacy did not restore');
await both('isi sesudah restore', async (side) => state(side));
await both('restore tanpa pertahankan', async (side) => answer(await call(side, 'POST', '/restore', { body: { file: saved[side].good, keepLocal: false } })));
await both('isi sesudah tanpa pertahankan', async (side) => state(side));
const commands = (side) => readFileSync(`${process.env.FR_STATES}/${side}.log`, 'utf8').trim().split('\n');
check('perintah layanan', commands('legacy'), commands('rust'));
await both('jumlah arsip', async (side) => readdirSync(join(root, side, 'arsip')).length);
await finish();
