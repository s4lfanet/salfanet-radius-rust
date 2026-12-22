// /api/collector/ont-removals (GET, POST) and /api/collector/ont-removals/:id (PATCH) on both backends, each on its
// own copy of the database. Compared: the responses and the task, bell and collector-bell rows left behind, with the
// instants that compareTables leaves out.
// Known gaps: the legacy side also sends web push to a technician who shares a task, web push and FCM to the
// collector, and push to the admin apps; Rust writes only the rows. Nothing here can show those.
// Not covered: the 409 of two people finishing a task at the same moment, which needs a concurrent request.
// Node builds "last month" from the server's zone; the runner is in UTC, like Rust's calculation.
import { readFileSync } from 'node:fs';
import { SignJWT } from 'jose';
import { compareTables, compareTimes, finish, scenario, seed } from './write-diff.mjs';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const mint = (id) => new SignJWT({ id, role: 'collector', type: 'admin_user' }).setProtectedHeader({ alg: 'HS256' })
  .setIssuedAt().setExpirationTime('1h').sign(new TextEncoder().encode(fixtures.secrets.portal));
const as = async (id) => `collector-token=${await mint(id)}`;

const DAY = 86_400_000;
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const ago = (days) => sql(Date.now() - days * DAY);
const old = ago(200);
const PATH = '/api/collector/ont-removals';

await seed(`INSERT INTO pppoe_areas (id, name, isActive, createdAt, updatedAt) VALUES ('on_area', 'Area ONT', 1, '${old}', '${old}')`);
await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('on_plan', 'Paket ONT', 100000, '${old}', '${old}', 10, 10, 'grp_on', 'MONTHS', 1)`);
for (const id of ['oc1', 'oc2', 'oc3', 'oc_empty']) {
  await seed(`INSERT INTO admin_users (id, username, password, name, role, isActive, createdAt, updatedAt)
    VALUES ('${id}', '${id}', 'x', 'Kolektor ${id}', 'COLLECTOR', 1, '${old}', '${old}')`);
}
// name, customer id, phone, address and area are all optional on the customer.
const customer = (id, status, o = {}) => seed(`INSERT INTO pppoe_users (id, username, password, name, phone, address, customer_id, status, profileId, areaId, createdAt, updatedAt)
  VALUES ('${id}', 'u-${id}', 'pw', '${o.name ?? `Pelanggan ${id}`}', '${o.phone ?? '0812000'}', ${o.address === null ? 'NULL' : `'${o.address ?? 'Jl. Mawar 1'}'`}, ${o.cid ? `'${o.cid}'` : 'NULL'}, '${status}',
  ${o.plan === null ? 'NULL' : "'on_plan'"}, ${o.area === null ? 'NULL' : "'on_area'"}, '${old}', '${old}')`);
await customer('s1', 'suspended', { cid: 'CID0001' });
await customer('s2', 'isolated', { name: '', plan: null, area: null, address: null, phone: '' });
await customer('s3', 'suspended', { cid: 'CID0003' });
await customer('s4', 'isolated');
await customer('a1', 'active');
await customer('a2', 'active');
await customer('b1', 'blocked');
await customer('iu', 'ISOLATED');
await customer('many', 'suspended');

const task = (id, user, collector, o = {}) => seed(`INSERT INTO ont_removal_tasks (id, username, assigned_technician_id, assigned_collector_id, status, reason, created_by_id, createdAt, updatedAt,
    completedAt, completedNotes, cancelReason, cancelled_by, cancelledAt, completed_by_id, completed_by_role)
  VALUES ('${id}', '${user}', ${o.tech ? `'${o.tech}'` : 'NULL'}, ${collector ? `'${collector}'` : 'NULL'}, '${o.status ?? 'PENDING'}', ${o.reason ? `'${o.reason}'` : 'NULL'}, 'super', '${o.created ?? ago(1)}', '${old}',
    ${o.done ? `'${o.done}'` : 'NULL'}, ${o.notes ? `'${o.notes}'` : 'NULL'}, ${o.cancel ? `'${o.cancel}'` : 'NULL'}, ${o.by ? `'${o.by}'` : 'NULL'}, ${o.cancelledAt ? `'${o.cancelledAt}'` : 'NULL'},
    ${o.doneBy ? `'${o.doneBy}'` : 'NULL'}, ${o.role ? `'${o.role}'` : 'NULL'})`);

// Tasks the PATCH steps work on (eligible customers stay eligible).
for (const id of ['pt_c1', 'pt_c2', 'pt_c3', 'pt_c4', 'pt_c5', 'pt_x1', 'pt_x2', 'pt_x3']) await task(id, 'u-s1', 'oc1', { reason: 'nunggak 3 bulan' });
await task('pt_other', 'u-s1', 'oc2');
await task('pt_none', 'u-s1', null);
await task('pt_done', 'u-s1', 'oc1', { status: 'COMPLETED', done: ago(3), notes: 'selesai', doneBy: 'oc1', role: 'collector' });
await task('pt_canc', 'u-s1', 'oc1', { status: 'CANCELLED', cancel: 'salah orang', by: 'super', cancelledAt: ago(3) });
await task('pt_canc2', 'u-s1', 'oc1', { status: 'CANCELLED', by: 'super', cancelledAt: ago(3) });
// Customers who are no longer cut off: the PATCH finds the task already cancelled.
await task('pt_stale', 'u-a1', 'oc1', { tech: 'tech_1' });
await task('pt_stale2', 'u-a1', 'oc2');
await task('pt_gone', 'u-nobody', 'oc1');
await task('pt_case', 'u-iu', 'oc1');

const A = await as('oc1');
const url = (id) => `${PATH}/${id}`;
const patch = (id, body, note, expect, cookie = A) => ({ method: 'PATCH', path: url(id), cookie, body, note, expect });
const denied = { status: 401, error: 'Unauthorized' };
const bad = (status, error) => ({ status, error });
const ok = { status: 200, success: true };
const TABLES = ['ont_removal_tasks', 'notifications', 'collector_notifications'];
// The list cancels several stale tasks at once, so their bell rows can share a millisecond.
const LOOP = { unordered: ['collector_notifications'] };

await scenario('ont-removals: akses', [
  { method: 'GET', path: PATH, cookie: '', note: 'GET tanpa cookie', expect: denied },
  { method: 'GET', path: PATH, cookie: 'collector-token=abc.def.ghi', note: 'GET token rusak', expect: denied },
  { method: 'GET', path: PATH, cookie: `next-auth.session-token=${fixtures.tokens.admin.super}`, note: 'GET cookie admin', expect: denied },
  { method: 'GET', path: PATH, cookie: `collector-token=${fixtures.tokens.collectorRoleChanged}`, note: 'GET kolektor yang kini finance', expect: denied },
  { method: 'POST', path: PATH, cookie: '', body: {}, note: 'POST tanpa cookie', expect: denied },
  { method: 'POST', path: PATH, cookie: A, body: { username: 'u-s1' }, note: 'POST ditolak', expect: bad(403, 'Cabut ONT hanya bisa diperintahkan oleh admin. Kerjakan tugas yang diberikan di menu Cabut ONT.') },
  { method: 'POST', path: PATH, cookie: A, body: '{', note: 'POST isi rusak tetap 403', expect: { status: 403 } },
  patch('pt_c1', { action: 'complete' }, 'PATCH tanpa cookie', denied, ''),
  patch('pt_c1', { action: 'complete' }, 'PATCH token rusak', denied, 'collector-token=abc.def.ghi'),
  patch('pt_c1', { action: 'complete' }, 'PATCH cookie admin', denied, `next-auth.session-token=${fixtures.tokens.admin.super}`),
  patch('pt_c1', { action: 'complete' }, 'PATCH kolektor yang kini finance', denied, `collector-token=${fixtures.tokens.collectorRoleChanged}`),
]);
await compareTables(TABLES, LOOP);

await scenario('ont-removals: ubah tugas, ditolak', [
  patch('pt_c1', '{', 'JSON rusak', bad(500, 'Internal server error')),
  patch('pt_c1', 'null', 'null', bad(500, 'Internal server error')),
  patch('pt_c1', {}, 'tanpa aksi', bad(400, 'action harus complete atau cancel')),
  patch('pt_c1', '[1]', 'larik', bad(400, 'action harus complete atau cancel')),
  patch('pt_c1', { action: 'selesai' }, 'aksi lain', { status: 400 }),
  patch('pt_c1', { action: 5 }, 'aksi angka', { status: 400 }),
  patch('pt_c1', { action: 'Complete' }, 'huruf besar', { status: 400 }),
  patch('pt_c1', { action: 'cancel' }, 'batal tanpa alasan', bad(400, 'Alasan wajib diisi jika tugas tidak bisa dikerjakan')),
  patch('pt_c1', { action: 'cancel', notes: '   ' }, 'batal alasan spasi', { status: 400 }),
  patch('pt_c1', { action: 'cancel', notes: 5 }, 'batal alasan angka', { status: 400 }),
  patch('pt_c1', { action: 'cancel', notes: ['x'] }, 'batal alasan larik', { status: 400 }),
  patch('nope', { action: 'complete' }, 'tugas tidak ada', bad(404, 'Task tidak ditemukan')),
  patch('pt_other', { action: 'complete' }, 'tugas kolektor lain', bad(403, 'Anda tidak ditugaskan pada task ini')),
  patch('pt_none', { action: 'complete' }, 'tugas tanpa kolektor', { status: 403 }),
  patch('pt_c1', { action: 'complete' }, 'tugas orang lain, kolektor lain', { status: 403 }, await as('oc2')),
  patch('pt_done', { action: 'complete' }, 'sudah selesai', bad(400, 'Task sudah tidak pending')),
  patch('pt_done', { action: 'cancel', notes: 'x' }, 'sudah selesai, batal', { status: 400 }),
  patch('pt_canc', { action: 'complete' }, 'sudah dibatalkan, ada alasan', bad(400, 'Tugas sudah dibatalkan: salah orang')),
  patch('pt_canc2', { action: 'complete' }, 'sudah dibatalkan, tanpa alasan', bad(400, 'Tugas sudah dibatalkan')),
  patch('pt_stale', { action: 'complete' }, 'pelanggan sudah aktif lagi', bad(400, 'Tugas sudah dibatalkan: Pelanggan berlangganan kembali')),
  patch('pt_stale', { action: 'complete' }, 'lagi, sudah dibatalkan sistem', bad(400, 'Tugas sudah dibatalkan: Pelanggan berlangganan kembali')),
  patch('pt_gone', { action: 'cancel', notes: 'x' }, 'pelanggan sudah dihapus', { status: 400 }),
  patch('pt_case', { action: 'complete' }, 'status ISOLATED huruf besar bukan terisolir', { status: 400 }),
]);
await compareTables(TABLES, LOOP);

const long = 'é'.repeat(100);
await scenario('ont-removals: ubah tugas, berhasil', [
  patch('pt_c1', { action: 'complete', notes: '  sudah dicabut  ' }, 'selesai dengan catatan', ok),
  patch('pt_c1', { action: 'complete' }, 'lagi: sudah selesai', bad(400, 'Task sudah tidak pending')),
  patch('pt_c2', { action: 'complete' }, 'selesai tanpa catatan', ok),
  patch('pt_c3', { action: 'complete', notes: long }, 'selesai, catatan panjang dipotong di bel', ok),
  patch('pt_c4', { action: 'complete', notes: 5 }, 'selesai, catatan angka jadi kosong', ok),
  patch('pt_c5', { action: 'complete', notes: '   ' }, 'selesai, catatan spasi', ok),
  patch('pt_x1', { action: 'cancel', notes: ' tidak ada orang ' }, 'batal dengan alasan', ok),
  patch('pt_x2', { action: 'cancel', notes: long }, 'batal, alasan panjang', ok),
  patch('pt_x3', { action: 'complete', notes: 'ok', extra: 1 }, 'bidang lain diabaikan', ok),
  patch('pt_x1', { action: 'cancel', notes: 'lagi' }, 'batal lagi', bad(400, 'Tugas sudah dibatalkan: tidak ada orang')),
]);
await compareTables(TABLES, LOOP);
await compareTimes('ont_removal_tasks', 'id', ['completedAt', 'cancelledAt', 'updatedAt'], { where: "id LIKE 'pt\\_%'" });

// The list: tasks of the signed-in collector, newest first with the open ones on top, and the whole table is
// reconciled first.
const month = (back) => { const d = new Date(); return Date.UTC(d.getUTCFullYear(), d.getUTCMonth() - back, 5, 12); };
await task('lt_p1', 'u-s1', 'oc3', { created: ago(5), reason: 'nunggak', tech: 'tech_1' });
await task('lt_p2', 'u-s2', 'oc3', { created: ago(2) });
await task('lt_p3', 'u-s3', 'oc3', { created: ago(8) });
await task('lt_a', 'u-a2', 'oc3', { created: ago(1) });                       // customer active: cancelled by the list
await task('lt_b', 'u-b1', 'oc3', { created: ago(1.5) });                     // blocked: not cut off either
await task('lt_gone', 'u-nobody', 'oc3', { created: ago(3) });
await task('lt_other', 'u-a2', 'oc2', { created: ago(1.2) });                 // someone else's task is reconciled too
await task('lt_d1', 'u-s1', 'oc3', { status: 'COMPLETED', created: ago(20), done: ago(1 / 24), notes: 'dicabut', doneBy: 'oc3', role: 'collector' });
await task('lt_d2', 'u-s4', 'oc3', { status: 'COMPLETED', created: ago(60), done: sql(month(1)), doneBy: 'tech_1', role: 'technician' });
await task('lt_d3', 'u-s4', 'oc3', { status: 'COMPLETED', created: ago(90), done: sql(month(2)), doneBy: 'oc3', role: 'collector' });
// A second task finished two months back: the legacy server in Jakarta counts that month as "last month".
await task('lt_d4', 'u-s4', 'oc3', { status: 'COMPLETED', created: ago(91), done: sql(month(2)), doneBy: 'oc3', role: 'collector' });
await task('lt_c1', 'u-s3', 'oc3', { status: 'CANCELLED', created: ago(10), cancel: 'tidak ketemu', by: 'oc3', cancelledAt: ago(9) });
await task('lt_nu', 'u-nocust', 'oc3', { status: 'CANCELLED', created: ago(11), cancel: 'x', by: 'system', cancelledAt: ago(9) });
for (let i = 0; i < 105; i++) await task(`lm_${String(i).padStart(3, '0')}`, 'u-many', 'oc2', { created: sql(Date.now() - (40 + i) * 3_600_000) });
const get = (note, who, expect = { status: 200 }) => ({ method: 'GET', path: PATH, cookie: who, note, expect });
await scenario('ont-removals: daftar', [
  get('kolektor oc3: campuran', await as('oc3'), { status: 200, lastMonth: 2 }),
  get('kolektor oc3 lagi: tidak berubah', await as('oc3')),
  get('kolektor oc2: 105 tugas, dipotong 100', await as('oc2')),
  get('kolektor oc1: hasil ubah tugas', A),
  get('kolektor tanpa tugas', await as('oc_empty')),
]);
await compareTables(TABLES, LOOP);
await compareTimes('ont_removal_tasks', 'id', ['completedAt', 'cancelledAt', 'updatedAt'], { where: "id LIKE 'lt\\_%'" });
await finish();
