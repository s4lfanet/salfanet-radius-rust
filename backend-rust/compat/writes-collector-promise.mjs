// POST /api/collector/promise on both backends, each on its own copy of the database.
// Compared: the responses, and the promise, customer, bell and RADIUS rows left behind. promiseDate is a future
// date by nature, so steps that echo it say so with `future` and the date check skips that one field.
// Known gaps: the legacy side also re-enables the router secret, kicks the session, sends the CoA, and pushes to the
// customer and the admins; Rust does none of it. Nothing here can show those, so nothing here claims them.
// A time without an offset is local time: Node runs on Jakarta time here, and so is the company.
import { readFileSync } from 'node:fs';
import { SignJWT } from 'jose';
import { compareTables, compareTimes, finish, scenario, seed } from './write-diff.mjs';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const mint = (id) => new SignJWT({ id, role: 'collector', type: 'admin_user' }).setProtectedHeader({ alg: 'HS256' })
  .setIssuedAt().setExpirationTime('1h').sign(new TextEncoder().encode(fixtures.secrets.portal));
const as = async (id) => `collector-token=${await mint(id)}`;

const DAY = 86_400_000;
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const old = sql(Date.now() - 200 * DAY);
const PATH = '/api/collector/promise';

await seed(`INSERT INTO pppoe_areas (id, name, isActive, createdAt, updatedAt) VALUES ('pr_area_a', 'Area PR A', 1, '${old}', '${old}'), ('pr_area_b', 'Area PR B', 1, '${old}', '${old}')`);
await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('pr_plan', 'Paket PR', 100000, '${old}', '${old}', 10, 10, 'grp_pr', 'MONTHS', 1)`);
const collector = (id, area, routers) => seed(`INSERT INTO admin_users (id, username, password, name, role, isActive, area_id, collector_router_ids, createdAt, updatedAt)
  VALUES ('${id}', '${id}', 'x', 'Kolektor ${id}', 'COLLECTOR', 1, ${area ? `'${area}'` : 'NULL'}, ${routers ? `'${JSON.stringify(routers)}'` : 'NULL'}, '${old}', '${old}')`);
await collector('pr_a', 'pr_area_a', null);
await collector('pr_r', null, ['nas_1']);
await collector('pr_none', null, null);
await collector('pr_b', 'pr_area_b', null);

const customer = (id, o = {}) => seed(`INSERT INTO pppoe_users (id, username, password, name, phone, status, profileId, areaId, routerId, subscriptionType, postpaidIsolirMode, ipAddress, createdAt, updatedAt)
  VALUES ('${id}', 'u-${id}', 'pw-${id}', 'Pelanggan ${id}', '', '${o.status ?? 'active'}', ${o.profile === null ? 'NULL' : `'${o.profile ?? 'pr_plan'}'`}, '${o.area ?? 'pr_area_a'}',
  ${o.router ? `'${o.router}'` : 'NULL'}, 'PREPAID', 'DUE_DATE', ${o.ip ? `'${o.ip}'` : 'NULL'}, '${old}', '${old}')`);
let n = 0;
const invoice = (id, user) => { n++; return seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, dueDate, createdAt, updatedAt, customerName, customerUsername, invoiceType, addonAmount)
  VALUES ('${id}', 'PR-${n}', '${user}', 150000, 'PENDING', '${sql(Date.now() + 3 * DAY)}', '${old}', '${old}', 'Pelanggan ${user}', 'u-${user}', 'MONTHLY', 0)`); };

await customer('p1'); await invoice('i_p1', 'p1');
await customer('p2', { status: 'isolated', router: 'nas_1', ip: '10.8.0.5' });
await seed(`INSERT INTO radcheck (username, attribute, op, value, nas_identifier) VALUES
  ('u-p2', 'Auth-Type', ':=', 'Reject', 'nas_1'), ('u-p2', 'Auth-Type', ':=', 'Reject', 'nas_2'), ('u-p2', 'NAS-IP-Address', '==', '192.0.2.9', 'nas_1'), ('u-p2', 'Cleartext-Password', ':=', 'old', 'nas_1')`);
await seed(`INSERT INTO radusergroup (username, groupname, priority, nas_identifier) VALUES ('u-p2', 'isolir', 1, 'nas_1'), ('u-p2', 'isolir', 1, 'nas_2')`);
await seed(`INSERT INTO radreply (username, attribute, op, value, nas_identifier) VALUES
  ('u-p2', 'Reply-Message', ':=', 'Bayar dulu', 'nas_1'), ('u-p2', 'Reply-Message', ':=', 'Bayar dulu', 'nas_2'), ('u-p2', 'Framed-IP-Address', ':=', '10.0.0.1', 'nas_1')`);
await customer('p3', { status: 'isolated', router: null, profile: null });          // isolated, no plan, no router
await seed(`INSERT INTO radcheck (username, attribute, op, value) VALUES ('u-p3', 'Auth-Type', ':=', 'Reject')`);
await customer('p4', { status: 'isolated' });                                         // isolated, plan, no router, no address
await customer('p5', { status: 'ISOLATED' });                                         // wrong case: stays as it is
await customer('p6');                                                                 // already has an active promise
await seed(`INSERT INTO payment_promises (id, pppoe_user_id, promiseDate, status, created_by_role, latitude, longitude, createdAt, updatedAt)
  VALUES ('pp_old', 'p6', '2099-01-01 00:00:00', 'active', 'admin', 1, 1, '${old}', '${old}')`);
await customer('p7'); await seed(`INSERT INTO payment_promises (id, pppoe_user_id, promiseDate, status, created_by_role, latitude, longitude, createdAt, updatedAt)
  VALUES ('pp_done', 'p7', '2099-01-01 00:00:00', 'fulfilled', 'admin', 1, 1, '${old}', '${old}')`);  // an old, finished one does not block
await customer('p8', { area: 'pr_area_b' });                                          // someone else's area
await customer('p9'); await customer('p10'); await customer('p11'); await customer('p12'); await customer('p13');
await customer('p14', { router: 'nas_1' });
await customer('p15', { status: 'blocked' });
await invoice('i_p9', 'p9'); await invoice('i_other', 'p1');

const A = await as('pr_a');
const GPS = { latitude: -6.2, longitude: 106.8 };
const when = '2099-01-05T10:00:00Z';
const post = (body, note, expect, cookie = A, extra = {}) => ({ method: 'POST', path: PATH, cookie, body, note, expect, ...extra });
const promise = (userId, extra = {}, note, expect, who = A) => post({ userId, promiseDate: when, ...GPS, ...extra }, note, expect, who, { future: ['promiseDate'] });
const ok = { status: 201, success: true };
const denied = { status: 401, error: 'Unauthorized' };
const bad = (status, error) => ({ status, error });
const TABLES = ['payment_promises', 'pppoe_users', 'customer_app_notices', 'notifications', 'radcheck', 'radusergroup', 'radreply'];

await scenario('promise: akses dan isi', [
  post({ userId: 'p1' }, 'tanpa cookie', denied, ''),
  post({ userId: 'p1' }, 'token rusak', denied, 'collector-token=abc.def.ghi'),
  post({ userId: 'p1' }, 'cookie admin', denied, `next-auth.session-token=${fixtures.tokens.admin.super}`),
  post({ userId: 'p1' }, 'kolektor yang kini finance', denied, `collector-token=${fixtures.tokens.collectorRoleChanged}`),
  post('{', 'JSON rusak', bad(500, 'Internal server error')),
  post('null', 'null', bad(500, 'Internal server error')),
  post({}, 'kosong', bad(400, 'userId is required')),
  post({ userId: '' }, 'userId kosong', bad(400, 'userId is required')),
  post({ userId: 'p1' }, 'tanpa tanggal', bad(400, 'promiseDate is required')),
  post({ userId: 'p1', promiseDate: '' }, 'tanggal kosong', bad(400, 'promiseDate is required')),
  post({ userId: 'p1', promiseDate: 0 }, 'tanggal 0', bad(400, 'promiseDate is required')),
  post({ userId: 'p1', promiseDate: when }, 'tanpa GPS', bad(400, 'Lokasi GPS wajib diisi — aktifkan izin lokasi di perangkat Anda')),
  post({ userId: 'p1', promiseDate: when, latitude: -6.2 }, 'hanya lintang', { status: 400 }),
  post({ userId: 'p1', promiseDate: when, latitude: '-6.2', longitude: '106.8' }, 'GPS teks', { status: 400 }),
  post({ userId: 'p1', promiseDate: when, latitude: null, longitude: null }, 'GPS null', { status: 400 }),
  post({ userId: 'p1', promiseDate: 'besok', ...GPS }, 'tanggal bukan tanggal', bad(400, 'Invalid promiseDate')),
  post({ userId: 'p1', promiseDate: '2099-13-45', ...GPS }, 'tanggal mustahil', bad(400, 'Invalid promiseDate')),
  post({ userId: 'p1', promiseDate: {}, ...GPS }, 'tanggal objek', bad(400, 'Invalid promiseDate')),
  post({ userId: 'p1', promiseDate: '2020-01-01', ...GPS }, 'tanggal lampau', bad(400, 'Tanggal janji harus di masa depan')),
  post({ userId: 'p1', promiseDate: 1, ...GPS }, 'tanggal 1 ms', bad(400, 'Tanggal janji harus di masa depan')),
  post({ userId: 'p1', promiseDate: true, ...GPS }, 'tanggal true', bad(400, 'Tanggal janji harus di masa depan')),
  post({ userId: 'p1', promiseDate: new Date(Date.now() - 1000).toISOString(), ...GPS }, 'sedetik lalu', bad(400, 'Tanggal janji harus di masa depan')),
  post({ userId: 5, promiseDate: when, ...GPS }, 'userId angka', bad(500, 'Internal server error')),
  promise('nope', {}, 'pelanggan tidak ada', bad(404, 'User not found')),
  promise('p8', {}, 'area lain', bad(403, 'Pelanggan ini bukan di area atau router Anda')),
  promise('p1', {}, 'kolektor tanpa penugasan', { status: 403 }, await as('pr_none')),
  promise('p1', {}, 'kolektor area lain', { status: 403 }, await as('pr_b')),
  promise('p1', {}, 'kolektor router saja, pelanggan tanpa router', { status: 403 }, await as('pr_r')),
  promise('p6', {}, 'sudah ada janji aktif', bad(409, 'Pelanggan sudah memiliki janji bayar aktif. Batalkan dahulu jika ingin membuat yang baru.')),
  promise('p1', { invoiceId: 'nope' }, 'tagihan tidak ada', bad(400, 'Invalid invoiceId for this user')),
  promise('p1', { invoiceId: 'i_p9' }, 'tagihan orang lain', bad(400, 'Invalid invoiceId for this user')),
  promise('p1', { invoiceId: 5 }, 'tagihan angka', bad(500, 'Internal server error')),
  promise('p1', { notes: 5 }, 'catatan angka', bad(500, 'Internal server error')),
  promise('p1', { notes: 0 }, 'catatan 0', bad(500, 'Internal server error')),
  promise('p1', { notes: false }, 'catatan false', bad(500, 'Internal server error')),
  promise('p1', { notes: ['x'] }, 'catatan larik', bad(500, 'Internal server error')),
  promise('p1', { promiseDate: 'x'.repeat(40) }, 'tanggal panjang', bad(400, 'Invalid promiseDate')),
]);
await compareTables(TABLES);

const epoch = Date.parse('2099-04-05T05:00:00Z');
await scenario('promise: tercatat', [
  promise('p1', { invoiceId: 'i_p1', notes: '  bayar Jumat  ' }, 'aktif, dengan tagihan dan catatan', ok),
  promise('p1', {}, 'lagi: kini ada janji aktif', { status: 409 }),
  promise('p2', { promiseDate: '2099-03-04T20:00:00Z' }, 'terisolir di router nas_1: RADIUS dipulihkan', ok, await as('pr_a')),
  promise('p3', { promiseDate: '2099-02-03' }, 'terisolir tanpa paket dan router, tanggal saja', ok),
  promise('p4', { promiseDate: '2099-03-04T23:30:00+07:00' }, 'terisolir, paket tanpa router, zona +07:00', ok),
  promise('p5', { notes: '   ' }, 'status huruf besar tetap; catatan spasi jadi null', ok),
  promise('p7', { notes: null, promiseDate: epoch }, 'janji lama selesai tidak menghalangi; tanggal angka', ok),
  promise('p9', { invoiceId: 'i_p9', promiseDate: '2099-06-07T01:02:03.456Z' }, 'milidetik', ok),
  promise('p10', { latitude: 0, longitude: 0 }, 'GPS nol', ok),
  promise('p11', { latitude: -6.123456789012, longitude: 106.5 }, 'GPS banyak desimal', ok),
  promise('p12', { promiseDate: '2099-01-05 10:00:00' }, 'spasi pemisah, tanpa zona: waktu setempat', ok),
  promise('p13', { invoiceId: '' , notes: '' }, 'tagihan dan catatan kosong', ok),
  promise('p14', {}, 'kolektor router saja, pelanggan di routernya', ok, await as('pr_r')),
  promise('p15', {}, 'status blocked tetap', ok),
  promise('p8', {}, 'area lain tetap ditolak', { status: 403 }),
]);
await compareTables(TABLES);
await compareTimes('payment_promises', 'pppoe_user_id', ['promiseDate'], { where: "pppoe_user_id <> 'p6'" });
await finish();
