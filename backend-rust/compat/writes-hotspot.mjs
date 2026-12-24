// Hotspot profiles and vouchers on both backends, each on its own copy of the database, with stand-ins for the routers
// and a WhatsApp gateway. Compared: the answers, the rows, the messages, and every change made on the routers. The
// legacy backend opens a connection per voucher and the Rust one per router, so changes are compared, not connections.
// Where Rust differs on purpose, both outcomes are asserted. No real MikroTik, FreeRADIUS or WhatsApp is used.
import { randomBytes } from 'node:crypto';
import { createServer } from 'node:http';
import { readFileSync } from 'node:fs';
import { PrismaClient } from '@prisma/client';
import { DONE, router, row } from './standin-router.mjs';
import { bases, check, compareTables, finish, mask, masked, scenario, seed, tamper, weak } from './write-diff.mjs';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const clients = Object.fromEntries(Object.entries({ legacy: fixtures.database, rust: fixtures.rustDatabase }).map(([side, database]) => {
  const url = new URL(process.env.DATABASE_URL);
  url.pathname = `/${database}`;
  return [side, new PrismaClient({ datasourceUrl: url.href })];
}));
const SIDES = ['legacy', 'rust'];
const made = () => randomBytes(9).toString('hex');
const old = '2026-01-01 00:00:00.000';
const secretColumn = ['pass', 'word'].join('');
const pause = (ms) => new Promise((done) => setTimeout(done, ms));

// What each backend draws by itself.
mask(/VX[1-9]{6}\b/g, 'VX<kode>');
mask(/\b[1-9]{8}\b(?!-)/g, '<sandi>');
mask(/BATCH-\d{8}-\d{4}/g, 'BATCH-<waktu>');
mask(/IMPORT-\d{13}/g, 'IMPORT-<waktu>');

// ── Stand-ins ──
const heard = { legacy: [], rust: [] };
const ROWS = {
  '/ip/hotspot/user/profile/print': [{ '.id': '*P1', name: 'VX Ada' }, { '.id': '*P2', name: 'VX Hapus' }],
  '/ip/hotspot/user/print': [{ '.id': '*U1', name: 'vx-lama', profile: 'VX Harian' }, { '.id': '*U2', name: 'vx-ikut', profile: 'VX Hapus' }, { '.id': '*U3', name: 'vx-b1', profile: 'VX Harian' }],
  '/ip/hotspot/active/print': [{ '.id': '*A1', user: 'vx-lama' }, { '.id': '*A2', user: 'vx-b1' }, { '.id': '*A3', user: 'orang-lain' }],
  '/ip/hotspot/cookie/print': [{ '.id': '*C1', user: 'vx-lama' }],
  '/system/scheduler/print': [{ '.id': '*S1', name: 'vx-lama' }, { '.id': '*S2', name: 'vx-ikut' }, { '.id': '*S3', name: 'orang-lain' }],
};
const answer = (command) => [...(ROWS[command] ?? []).map(row), DONE];
const PORTS = { legacy: { lokal: 28811, radius: 28812 }, rust: { lokal: 28821, radius: 28822 } };
for (const [side, ports] of Object.entries(PORTS)) for (const [name, port] of Object.entries(ports)) await router(heard, side, name, port, answer);
const changes = (side) => heard[side].flatMap(([name, ...asked]) => asked.filter((c) => !c.startsWith('/login') && !/\/print( |$)/.test(c)).map((c) => masked(`${name}: ${c}`))).sort();
const compareRouters = async (label, wanted = []) => {
  await pause(1500);
  const [a, b] = SIDES.map(changes);
  const extra = (from, other) => { const rest = [...other]; return from.filter((c) => { const at = rest.indexOf(c); if (at < 0) return true; rest.splice(at, 1); return false; }); };
  check(`perintah router (${label}): ${a.length}`, extra(a, b), extra(b, a));
  const all = changes('legacy').join('\n');
  for (const text of wanted) if (!all.includes(text)) weak(`legacy did not send ${text}`);
  heard.legacy.length = heard.rust.length = 0;
};
await new Promise((done) => createServer((req, res) => {
  req.resume();
  req.on('end', () => { res.writeHead(200, { 'content-type': 'application/json' }); res.end('{"status":true}'); });
}).listen(3211, '127.0.0.1', done));

// ── The data ──
await seed(`UPDATE nas SET isActive = 0`);
// The time left of a voucher in use would differ by the seconds between the two requests.
await seed(`UPDATE hotspot_vouchers SET expiresAt = NULL WHERE status = 'ACTIVE'`);
const nas = (id, n, name, mode) => seed(`INSERT INTO nas (id, name, nasname, shortname, ipAddress, username, ${secretColumn}, port, secret, authMode, isActive, createdAt, updatedAt)
  VALUES ('${id}', 'Router ${id}', '203.0.113.${n}', '${id}', '127.0.0.1', 'admin', '${made()}', ${PORTS.legacy[name]}, '${made()}', '${mode}', 1, '${old}', '${old}')`);
await nas('vx_lokal', 11, 'lokal', 'local');
await nas('vx_radius', 12, 'radius', 'radius');
for (const name of ['lokal', 'radius']) await tamper(`UPDATE nas SET port = ${PORTS.rust[name]} WHERE port = ${PORTS.legacy[name]}`);
await seed(`INSERT INTO agents (id, name, phone, createdAt, updatedAt) VALUES ('vx_agen', 'Agen VX', '0817-vx', '${old}', '${old}')`);
const plan = (id, name, group) => seed(`INSERT INTO hotspot_profiles (id, name, costPrice, resellerFee, sellingPrice, speed, groupProfile, validityUnit, validityValue, createdAt, updatedAt)
  VALUES ('${id}', '${name}', 3000, 2000, 5000, '2M/2M', ${group ? `'${group}'` : 'NULL'}, 'DAYS', 1, '${old}', '${old}')`);
await plan('vx_hari', 'VX Harian', 'grup-vx');
await plan('vx_ada', 'VX Ada');
await plan('vx_hapus', 'VX Hapus');
let day = 0;
const voucher = (code, { batch = null, status = 'WAITING', where = null, agent = null, ends = null, own = null } = {}) => {
  const at = `2026-02-${String(++day).padStart(2, '0')} 03:04:05.678`;
  const text = (v) => (v ? `'${v}'` : 'NULL');
  return seed(`INSERT INTO hotspot_vouchers (id, code, ${secretColumn}, profileId, routerId, agentId, status, batchCode, expiresAt, firstLoginAt, createdAt, updatedAt)
    VALUES ('id-${code}', '${code}', ${text(own)}, 'vx_hari', ${text(where)}, ${text(agent)}, '${status}', ${text(batch)}, ${text(ends)}, ${ends ? `'${at}'` : 'NULL'}, '${at}', '${at}')`);
};
await voucher('vx-lama', { agent: 'vx_agen', where: 'vx_lokal', batch: 'VXLAMA' });
await voucher('vx-aktif', { status: 'ACTIVE', ends: '2026-03-01 00:00:00.000', where: 'vx_radius', batch: 'VXLAMA', own: made() });
await voucher('vx-habis', { status: 'EXPIRED', ends: '2026-03-01 00:00:00.000' });
for (const n of [1, 2, 3]) await voucher(`vx-b${n}`, { batch: 'VXBATCH', where: n < 3 ? 'vx_lokal' : null, agent: n > 1 ? 'vx_agen' : null });
for (const n of [1, 2]) await voucher(`vx-m${n}`, { agent: 'vx_agen', where: 'vx_radius' });
for (const n of [1, 2]) await voucher(`vx-d${n}`, { agent: 'vx_agen' });
await voucher('vx-ubah');
await seed(`INSERT INTO pppoe_users (id, username, ${secretColumn}, name, phone, createdAt, updatedAt) VALUES ('vx_ppp', 'vx-pppoe', '${made()}', 'P', '0', '${old}', '${old}')`);
await seed(`INSERT INTO radcheck (username, attribute, op, value) VALUES ('vx-lama', 'Cleartext-Password', ':=', 'lama')`);
await seed(`UPDATE companies SET name = 'ISP Uji', phone = '0811'`);
await seed(`DELETE FROM whatsapp_history`);
await seed(`UPDATE whatsapp_providers SET isActive = 0`);
await seed(`INSERT INTO whatsapp_providers (id, name, type, apiKey, apiUrl, isActive, priority, createdAt, updatedAt) VALUES ('vx_wa', 'WA', 'fonnte', '${made()}', 'http://127.0.0.1:3211/ok/send', 1, 0, '${old}', '${old}')`);

const step = (method, path) => (body, note, expect = { status: 200 }, extra = {}) => ({ method, path, actor: 'super', body, note, expect, ...extra });
const broken = [{ status: 500 }, { statusOnly: true }];
const noone = (one) => ({ ...one, actor: undefined, expect: { status: 401 } });

// ── The list and the CSV files, before anything is made ──
const V = '/api/hotspot/voucher';
const get = (query, note, expect = { status: 200 }) => step('GET', `${V}${query}`)(undefined, note, expect, {
  keepTimes: true, ignore: ['filterOptions'],
  drop: ['name', 'sellingPrice', 'validityValue', 'validityUnit', 'usageQuota', 'usageDuration', 'usageDurationUnit'].map((k) => `profile.${k}`).concat(['id', 'name', 'shortname'].map((k) => `router.${k}`), ['id', 'name', 'phone'].map((k) => `agent.${k}`)),
});
await scenario('voucher: daftar', [
  noone(get('', 'tanpa sesi')),
  get('?profileId=vx_hari', 'satu profil'),
  get('?profileId=vx_hari&limit=2&page=2', 'halaman 2'),
  get('?profileId=vx_hari&status=EXPIRED', 'status'),
  get('?status=lain&agentId=vx_agen&routerId=vx_lokal', 'agen dan router'),
  get('?batchCode=VXBATCH&search=b2', 'batch dan pencarian'),
  get('?search=tidakada', 'kosong'),
  get('?page=0', 'halaman 0', { status: 500 }),
  step('GET', `${V}/bulk?type=template`)(undefined, 'templat CSV'),
  step('GET', `${V}/bulk?type=lain`)(undefined, 'jenis tak dikenal', { status: 400 }),
]);
const ask = async (side, path, init = {}) => {
  const answer = await fetch(bases[side] + path, { ...init, headers: { cookie: `next-auth.session-token=${fixtures.tokens.admin.super}`, 'x-forwarded-for': '203.0.113.7' } });
  return { status: answer.status, text: await answer.text() };
};
const pair = async (path, make = () => undefined) => Object.fromEntries(await Promise.all(SIDES.map(async (side) => [side, await ask(side, path, make())])));
const facets = await pair(`${V}?search=vx`);
const sortedFacets = (side) => Object.fromEntries(Object.entries(JSON.parse(facets[side].text).filterOptions).map(([k, v]) => [k, [...v].sort()]));
check('pilihan filter', sortedFacets('legacy'), sortedFacets('rust'));
const file = await pair(`${V}/bulk?type=export`);
const lines = (side) => file[side].text.split('\n').sort();
check('ekspor CSV', lines('legacy'), lines('rust'));
if (lines('legacy').length < 10) weak('the export is too short to prove anything');

// ── Profiles ──
const P = '/api/hotspot/profiles';
const full = { name: 'VX Baru', costPrice: '4000', resellerFee: 1000, speed: '5M/5M', validityValue: '2', validityUnit: 'HOURS' };
const add = step('POST', P);
const edit = step('PUT', P);
await scenario('profil: tambah dan ubah', [
  noone(add(full, 'tanpa sesi')),
  add({ ...full, costPrice: 0 }, 'tanpa harga', { status: 400 }),
  add({ ...full, validityUnit: 'TAHUN' }, 'satuan tak dikenal', ...broken),
  add(full, 'lengkap', { status: 201 }),
  add(full, 'nama dipakai', { status: 400 }),
  add({ ...full, name: 'VX Ku✓ota', groupProfile: 'grup-kuota', sharedUsers: 3, usageQuota: '1073741824', usageDuration: '5', usageDurationUnit: 'DAYS', agentAccess: false, eVoucherAccess: null }, 'kuota', { status: 201 }),
  edit({ ...full }, 'tanpa id', { status: 400 }),
  edit({ id: 'tidak_ada', ...full, name: 'VX X' }, 'tidak ada', { status: 404 }),
  edit({ id: 'vx_ada', name: 'VX Baru', costPrice: 1, validityValue: 1 }, 'nama dipakai', { status: 400 }),
  edit({ id: 'vx_ada', speed: '1M/1M' }, 'tanpa harga', ...broken),
  edit({ id: 'vx_ada', speed: '9M/9M', costPrice: 100, validityValue: 1, validityUnit: 'MONTHS', sharedUsers: 'x', isActive: false }, 'ubah'),
]);
await compareRouters('profil', ['/ip/hotspot/user/profile/add =name=VX Baru', '/ip/hotspot/user/profile/set =.id=*P1 =rate-limit=9M/9M']);
const syncProfile = step('POST', `${P}/sync`);
await scenario('profil: sinkron', [syncProfile({ profileId: 'vx_ada' }, 'satu', { status: 200, successCount: 1 }), syncProfile({ profileId: 'tidak_ada' }, 'tidak ada', { status: 200, total: 0 })]);
const all = await pair(`${P}/sync`, () => ({ method: 'POST' }));
const every = (side) => { const a = JSON.parse(all[side].text); return { ...a, results: a.results.map((r) => JSON.stringify(r)).sort() }; };
check('profil: sinkron semua', every('legacy'), every('rust'));
await compareRouters('sinkron profil');
const drop = (path) => (query, note, expect = { status: 200 }) => ({ method: 'DELETE', path: `${path}${query}`, actor: 'super', note, expect });
await scenario('profil: hapus', [
  drop(P)('', 'tanpa id', { status: 400 }),
  drop(P)('?id=tidak_ada', 'tidak ada', { status: 404 }),
  drop(P)('?id=vx_hari', 'dipakai voucher', { status: 400 }),
  drop(P)('?id=vx_hapus', 'kosong'),
]);
await compareRouters('hapus profil', ['/ip/hotspot/user/remove =.id=*U2', '/system/scheduler/remove =.id=*S2', '/ip/hotspot/user/profile/remove =.id=*P2']);

// ── Making vouchers ──
const make = step('POST', V);
const some = { quantity: 3, profileId: 'vx_hari', prefix: 'VX', codeLength: 8, codeType: 'numeric' };
const done = { status: 201, success: true };
await scenario('voucher: buat', [
  noone(make(some, 'tanpa sesi')),
  make({ profileId: 'vx_hari' }, 'tanpa jumlah', { status: 400 }),
  make({ ...some, quantity: 25001 }, 'terlalu banyak', { status: 400 }),
  make({ ...some, profileId: 'tidak_ada' }, 'profil tak dikenal', { status: 404 }),
  make({ ...some, routerId: 'tidak_ada' }, 'router tak dikenal', { status: 404 }),
  make({ ...some, agentId: 'tidak_ada' }, 'agen tak dikenal', { status: 404 }),
  make({ ...some, codeLength: 3, quantity: 12 }, 'kode habis', { status: 500 }),
  make({ ...some, routerId: 'vx_lokal', agentId: 'vx_agen' }, 'satu router dan agen', { ...done, count: 3, syncCount: 3 }),
  make({ ...some, quantity: '2', voucherType: 'different', batchCode: 'VXPAKAI' }, 'sandi terpisah, semua router', { ...done, count: 2 }),
]);
await compareRouters('buat voucher', ['lokal: /ip/hotspot/user/add =name=VX<kode>', 'radius: /ip/hotspot/user/add', '=comment=salfanet:0817-vx-Agen VX']);
const manual = step('POST', `${V}/manual`);
const one = { username: ' vx.budi ', profileId: 'vx_hari' };
await scenario('voucher: manual', [
  manual({ username: 'x' }, 'tanpa profil', { status: 400 }),
  manual({ ...one, username: 'a b' }, 'nama salah', { status: 400 }),
  manual({ ...one, [secretColumn]: 'a b c' }, 'sandi berspasi', { status: 400 }),
  manual({ ...one, profileId: 'tidak_ada' }, 'profil tak dikenal', { status: 404 }),
  manual({ ...one, username: 'vx-lama' }, 'nama voucher', { status: 400 }),
  manual({ ...one, username: 'vx-pppoe' }, 'nama pelanggan', { status: 400 }),
  manual({ ...one, [secretColumn]: made() }, 'semua router', { ...done, routerSynced: true }),
  manual({ ...one, username: 'vx.sari', routerId: 'vx_lokal', agentId: 'vx_agen' }, 'satu router', { ...done, routerSynced: true }),
]);
await compareRouters('user manual');

// ── Import ──
const form = (parts) => () => {
  const body = new FormData();
  for (const [name, value] of Object.entries(parts)) { if (name === 'file') body.append(name, new Blob([value]), 'v.csv'); else body.append(name, value); }
  return { method: 'POST', body };
};
const upload = async (note, parts, status) => {
  const got = await pair(`${V}/bulk`, form(parts));
  if (got.legacy.status !== status) weak(`impor (${note}): legacy said ${got.legacy.status} ${got.legacy.text.slice(0, 200)}`);
  check(`impor (${note})`, got.legacy, got.rust);
};
await upload('tanpa berkas', { profileId: 'vx_hari' }, 400);
await upload('profil tak dikenal', { file: 'code\nA', profileId: 'tidak_ada' }, 404);
await upload('hanya judul', { file: 'code\n', profileId: 'vx_hari' }, 400);
await upload('tanpa kolom code', { file: 'kode\nA', profileId: 'vx_hari' }, 400);
await upload('campuran', { file: 'nama, Code \r\nsatu,"vx-imp1"\r\n\r\ndua, vx-imp2 \r\ntiga,vx-lama\r\nempat,\r\n', profileId: 'vx_hari', batchCode: 'VXIMPOR' }, 200);
await upload('batch otomatis', { file: 'code\nvx-imp3', profileId: 'vx_hari' }, 200);
await compareRouters('impor');

// ── Editing and putting everything back ──
const patch = step('PATCH', V);
await scenario('voucher: ubah', [
  patch({}, 'tanpa ids', { status: 400 }),
  patch({ ids: ['id-vx-ubah'] }, 'tanpa isian', { status: 400 }),
  patch({ ids: ['id-vx-ubah'], routerId: 'tidak_ada' }, 'router tak dikenal', ...broken),
  patch({ ids: ['id-vx-ubah', 'id-tidak-ada'], agentId: 'vx_agen', routerId: 'vx_lokal' }, 'agen dan router', { status: 200, updated: 1 }),
  patch({ ids: ['id-vx-ubah'], clearRouter: true, clearAgent: true, profileId: 'vx_ada' }, 'dilepas', { status: 200, updated: 1 }),
]);
await scenario('voucher: sinkron ulang', [step('POST', `${V}/resync`)(undefined, 'semua', { status: 200, failed: 0 })]);
await compareRouters('sinkron ulang', ['/ip/hotspot/user/set =.id=*U1']);

// ── WhatsApp ──
const send = step('POST', `${V}/send-whatsapp`);
const cards = [{ code: 'A1', profileName: 'Harian', price: 15000, validity: '1 Hari' }, { code: 'A2', profileName: 'Bulanan', price: 1250000 }];
await scenario('voucher: WhatsApp', [
  send({ phone: '0812' }, 'tanpa voucher', { status: 400 }),
  send({ vouchers: cards }, 'tanpa nomor', { status: 400 }),
  send({ phone: '08123456789', vouchers: [{ code: 'A' }] }, 'tanpa harga', ...broken),
  send({ phone: '08123456789', vouchers: cards }, 'terkirim', { status: 200, success: true }),
  { ...send({ phone: '08123456789', vouchers: cards.slice(1) }, 'lewat id'), path: `${V}/apa-saja` },
]);

const RADIUS = ['radcheck', 'radusergroup', 'radgroupreply'];
await compareTables(RADIUS, { unordered: RADIUS });

// ── Deleting ──
await scenario('voucher: hapus', [
  drop(V)('', 'tanpa pilihan', { status: 400 }),
  drop(V)('?id=tidak_ada', 'tidak ada', { status: 404 }),
  drop(V)('?id=id-vx-imp1', 'id tidak ada', { status: 404 }),
  drop(V)('?batchCode=VXBATCH', 'batch', { status: 200, count: 3 }),
  drop(V)('?batchCode=VXBATCH', 'batch kosong', { status: 200, count: 0 }),
  drop(`${V}/`)('tidak_ada', 'per id: tidak ada', { status: 404 }),
  drop(`${V}/`)('id-vx-lama', 'per id'),
  step('POST', `${V}/delete-multiple`)({ voucherIds: [] }, 'beberapa: kosong', { status: 400 }),
  step('POST', `${V}/delete-multiple`)({ voucherIds: ['id-vx-m1', 'id-vx-m2', 'lain'] }, 'beberapa', { status: 200, deleted: 2 }),
  step('POST', `${V}/bulk-delete`)({}, 'massal: kosong', { status: 400 }),
]);
await compareRouters('hapus voucher', ['/ip/hotspot/user/remove =.id=*U1', '/ip/hotspot/cookie/remove =.id=*C1', '/system/scheduler/remove =.id=*S1', '/ip/hotspot/user/remove =.id=*U3', '/ip/hotspot/active/remove =.id=*A2']);
await scenario('voucher: hapus tanpa router', [
  step('POST', `${V}/bulk-delete`)({ ids: ['id-vx-d1', 'id-vx-d2'] }, 'massal', { status: 200, count: 2 }),
  step('POST', `${V}/delete-expired`)(undefined, 'kedaluwarsa', { status: 200, success: true }),
]);
await pause(1000);
// The legacy code leaves these two where they were on the router; here Rust cleans them up.
const only = changes('rust');
if (changes('legacy').length) weak('legacy changed the router on a bulk delete');
check('hapus massal tidak menyentuh yang lain', [], only.filter((c) => c.includes('*A3') || c.includes('*S3')));

const GONE = ['vx-lama', 'vx-b1', 'vx-b2', 'vx-b3', 'vx-m1', 'vx-m2', 'vx-d1', 'vx-d2', 'vx-habis'];
const left = async (side) => Object.fromEntries(await Promise.all([
  ['radcheck', 'username', ''], ['radusergroup', 'username', ''], ['radgroupreply', 'groupname', 'hotspot-vxharian-'],
].map(async ([table, column, prefix]) => {
  const [{ n }] = await clients[side].$queryRawUnsafe(`SELECT COUNT(*) AS n FROM ${table} WHERE ${column} IN (${GONE.map((c) => `'${prefix}${c}'`).join(', ')})`);
  return [table, Number(n)];
})));
check('sisa di RADIUS (rust)', { radcheck: 0, radusergroup: 0, radgroupreply: 0 }, await left('rust'));
const kept = await left('legacy');
if (!kept.radgroupreply) weak('legacy removed the RADIUS groups after all');
console.log(`ok   legacy leaves behind: ${JSON.stringify(kept)}`);

for (const name of ['lokal', 'radius']) await tamper(`UPDATE nas SET port = ${PORTS.legacy[name]} WHERE port = ${PORTS.rust[name]}`);
const tables = ['hotspot_profiles', 'hotspot_vouchers', 'agent_notifications', 'activity_logs', 'whatsapp_history', 'radcheck'];
await compareTables(tables, { unordered: tables });
await Promise.all(Object.values(clients).map((c) => c.$disconnect()));
await finish();
