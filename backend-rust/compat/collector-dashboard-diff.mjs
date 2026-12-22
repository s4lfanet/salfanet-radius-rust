// GET /api/collector/dashboard on both backends, each on its own copy of the database.
// Node runs with TZ=Asia/Jakarta (as deployed) and the company zone is Asia/Jakarta, so the month and day edges
// below are Jakarta midnights. The expected figures on the legacy side prove that the edges are really tested.
import { readFileSync } from 'node:fs';
import { SignJWT } from 'jose';
import { finish, scenario, seed } from './write-diff.mjs';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const mint = (id) => new SignJWT({ id, role: 'collector', type: 'admin_user' }).setProtectedHeader({ alg: 'HS256' })
  .setIssuedAt().setExpirationTime('1h').sign(new TextEncoder().encode(fixtures.secrets.portal));
const as = async (id) => `collector-token=${await mint(id)}`;

const DAY = 86_400_000;
const WIB = 7 * 3_600_000;
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const old = sql(Date.now() - 200 * DAY);
const PATH = '/api/collector/dashboard';
const todayStart = Math.floor((Date.now() + WIB) / DAY) * DAY - WIB;

await seed(`UPDATE companies SET timezone = 'Asia/Jakarta'`);
await seed(`INSERT INTO pppoe_areas (id, name, isActive, createdAt, updatedAt) VALUES ('db_area_a', 'Area DB A', 1, '${old}', '${old}'), ('db_area_b', 'Area DB B', 1, '${old}', '${old}')`);
const collector = (id, area, routers) => seed(`INSERT INTO admin_users (id, username, password, name, role, isActive, area_id, collector_router_ids, createdAt, updatedAt)
  VALUES ('${id}', '${id}', 'x', 'Kolektor ${id}', 'COLLECTOR', 1, ${area ? `'${area}'` : 'NULL'}, ${routers ? `'${JSON.stringify(routers)}'` : 'NULL'}, '${old}', '${old}')`);
await collector('db_a', 'db_area_a', null);
await collector('db_r', null, ['nas_1']);
await collector('db_ar', 'db_area_a', ['nas_1']);
await collector('db_none', null, null);
await collector('db_other', 'db_area_b', null);

const customer = (id, area, router, status = 'active') => seed(`INSERT INTO pppoe_users (id, username, password, name, phone, status, areaId, routerId, createdAt, updatedAt)
  VALUES ('${id}', 'u-${id}', 'pw', 'Pelanggan ${id}', '', '${status}', ${area ? `'${area}'` : 'NULL'}, ${router ? `'${router}'` : 'NULL'}, '${old}', '${old}')`);
await customer('d1', 'db_area_a', 'nas_1');
await customer('d2', 'db_area_a', 'nas_2', 'suspended');
await customer('d3', 'db_area_a', null, 'isolated');
await customer('d4', 'db_area_b', 'nas_1', 'isolated');
await customer('d5', 'db_area_a', 'nas_1', 'blocked');

let n = 0;
// amount is a distinct power-of-two-like figure per invoice, so a wrong set cannot add up to the right total.
const invoice = (user, amount, o = {}) => {
  n++;
  return seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, invoiceType, dueDate, paidAt, paid_by_id, paymentMethod, createdAt, updatedAt, addonAmount)
    VALUES ('db_i${n}', 'DB-${n}', ${user ? `'${user}'` : 'NULL'}, ${amount}, '${o.status ?? 'PENDING'}', '${o.type ?? 'MONTHLY'}', '${o.due ?? '2025-03-10 00:00:00'}',
      ${o.paidAt ? `'${o.paidAt}'` : 'NULL'}, ${o.by ? `'${o.by}'` : 'NULL'}, ${o.method === undefined ? 'NULL' : `'${o.method}'`}, '${old}', '${old}', 0)`);
};
const paid = (by, paidAt, method, extra = {}) => ({ status: 'PAID', by, paidAt, method, ...extra });
// March 2025 in Jakarta: from 28 Feb 17:00:00.000 to 31 Mar 16:59:59.999 UTC.
await invoice('d1', 1, paid('db_a', '2025-02-28 16:59:59.999', 'cash'));
await invoice('d1', 2, paid('db_a', '2025-02-28 17:00:00.000', 'cash'));
await invoice('d2', 4, paid('db_a', '2025-03-31 16:59:59.999', 'transfer'));
await invoice('d2', 8, paid('db_a', '2025-03-31 17:00:00.000', 'transfer'));
await invoice('d3', 16, paid('db_a', '2025-03-15 03:00:00', 'discount'));
await invoice('d3', 32, paid('db_a', '2025-03-15 03:00:00', undefined));
await invoice('d1', 64, paid('db_a', '2025-03-15 03:00:00', ''));
await invoice('d4', 128, paid('db_a', '2025-03-15 03:00:00', 'qris'));          // customer now outside the area
await invoice(null, 256, paid('db_a', '2025-03-15 03:00:00', 'cash'));          // no customer
await invoice('d1', 512, paid('db_other', '2025-03-15 03:00:00', 'cash'));      // someone else's collection
// Due-date edges, open bills.
await invoice('d1', 1024, { due: '2025-02-28 16:59:59.999' });
await invoice('d1', 2048, { due: '2025-02-28 17:00:00.000' });
await invoice('d2', 4096, { due: '2025-03-31 16:59:59.999', status: 'OVERDUE' });
await invoice('d2', 8192, { due: '2025-03-31 17:00:00.000' });
await invoice('d3', 16384, { status: 'CANCELLED' });
await invoice('d3', 32768, { type: 'TOPUP' });
await invoice('d4', 65536);                                                       // other area
await invoice('d5', 131072);
// Today.
await invoice('d1', 262144, paid('db_a', sql(todayStart), 'cash', { due: sql(todayStart) }));
await invoice('d2', 524288, paid('db_a', sql(todayStart - 1), 'cash'));
await invoice('d3', 1048576, paid('db_a', sql(Date.now()), 'transfer'));
await invoice('d4', 2097152, paid('db_r', sql(Date.now()), 'cash'));

const A = await as('db_a');
const get = (query, note, expect, cookie = A) => ({ method: 'GET', path: `${PATH}${query}`, cookie, note, expect });
const denied = { status: 401, error: 'Unauthorized' };
const sum = (values) => ({ status: 200, ...Object.fromEntries(Object.entries(values).map(([k, v]) => [`summary.${k}`, v])) });

await scenario('dashboard: akses', [
  get('', 'tanpa cookie', denied, ''),
  get('', 'token rusak', denied, 'collector-token=abc.def.ghi'),
  get('', 'cookie admin', denied, `next-auth.session-token=${fixtures.tokens.admin.super}`),
  get('', 'kolektor yang kini finance', denied, `collector-token=${fixtures.tokens.collectorRoleChanged}`),
]);
await scenario('dashboard: angka', [
  get('?period=2025-03', 'batas bulan WIB', sum({ period: '2025-03', total_amount: 2 + 4 + 16 + 32 + 64 + 128 + 256, discount_amount: 16, cash_amount: 2 + 32 + 64 + 256, transfer_amount: 4 + 128, today_amount: 262144 + 1048576, today_count: 2, isolir_count: 2 })),
  get('?period=2025-02', 'bulan sebelumnya', sum({ total_amount: 1, unpaid_amount: 1024 })),
  get('?period=2025-04', 'bulan sesudahnya', sum({ total_amount: 8, unpaid_amount: 8192 })),
  get('', 'bulan ini', { status: 200 }),
  get('?period=2025-13', 'bulan tidak sah: bulan ini', { status: 200 }),
  get('?period=2025-3', 'format pendek: bulan ini', { status: 200 }),
  get('?period=', 'kosong', { status: 200 }),
  get('?period=0026-01', 'tahun dua angka', sum({ period: '26-01', total_amount: 0 })),
  get('?period=2025-03&period=2025-04', 'dua nilai: yang pertama', sum({ period: '2025-03' })),
  get('?period=2025-03&areaId=db_area_a', 'saring area', { status: 200 }),
  get('?period=2025-03&areaId=db_area_b', 'area di luar tugas', sum({ total_amount: 0, bill_count: 0, isolir_count: 0 })),
  get('?period=2025-03&routerId=nas_1', 'saring router', { status: 200 }),
  get('?period=2025-03&areaId=db_area_a&routerId=nas_2', 'saring keduanya', { status: 200 }),
  get('?period=2025-03&areaId=&routerId=', 'saringan kosong', sum({ total_amount: 502 })),
  get('?period=2025-03', 'router saja', { status: 200 }, await as('db_r')),
  get('?period=2025-03', 'area dan router', { status: 200 }, await as('db_ar')),
  get('?period=2025-03', 'tanpa penugasan', sum({ bill_count: 0, isolir_count: 0 }), await as('db_none')),
  get('?period=2025-03&areaId=db_area_a', 'tanpa penugasan, disaring', { status: 200 }, await as('db_none')),
  get('?period=2025-03', 'kolektor area lain', { status: 200 }, await as('db_other')),
]);
await finish();
