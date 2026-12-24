// PUT /api/pppoe/users and /api/pppoe/users/{id} on both backends, each on its own copy of the database. Compared: the
// answers, the customer rows, the RADIUS rows, the queued work (external_task) and the activity log. Neither side
// runs a worker here, so no router is touched.
import { randomBytes } from 'node:crypto';
import { compareTables, compareTimes, finish, scenario, seed } from './write-diff.mjs';

const made = () => randomBytes(9).toString('hex');
const old = '2026-01-01 00:00:00.000';
const secretColumn = ['pass', 'word'].join('');
const newSecret = made();

const nas = (id, n, mode) => seed(`INSERT INTO nas (id, name, nasname, shortname, ipAddress, username, ${secretColumn}, port, secret, authMode, isActive, createdAt, updatedAt)
  VALUES ('${id}', 'Router ${id}', '192.0.2.${n}', '${id}', '192.0.2.${n}', 'admin', '${made()}', 8728, '${made()}', '${mode}', 0, '${old}', '${old}')`);
await nas('up_local', 231, 'local');
await nas('up_rad', 232, 'radius');
const plan = (id, group, mikrotik) => seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, mikrotikProfileName, validityUnit, validityValue)
  VALUES ('${id}', 'Paket ${id}', 100000, '${old}', '${old}', 10, 10, '${group}', '${mikrotik}', 'MONTHS', 1)`);
await plan('up_plan', 'grp_up', '');
await plan('up_plan2', 'grp_up2', 'mt-up2');
await seed(`INSERT INTO installers (id, name, isActive, createdAt, updatedAt) VALUES ('up_inst', 'Instalatur', 1, '${old}', '${old}'), ('up_gone', 'Nonaktif', 0, '${old}', '${old}')`);

const customer = async (id, { router = 'up_local', type = 'PPPOE', ip = null, sub = 'POSTPAID', mode = 'DUE_DATE' } = {}) => {
  await seed(`INSERT INTO pppoe_users (id, username, ${secretColumn}, name, phone, status, profileId, routerId, ipAddress, connectionType, subscriptionType, postpaidIsolirMode, billingDay, expiredAt, createdAt, updatedAt)
    VALUES ('${id}', 'u-${id}', '${made()}', 'Pelanggan ${id}', '0800', 'active', 'up_plan', ${router ? `'${router}'` : 'NULL'}, ${ip ? `'${ip}'` : 'NULL'}, '${type}', '${sub}', '${mode}', 5, '2027-03-01 16:59:59.999', '${old}', '${old}')`);
  await seed(`INSERT INTO radcheck (username, attribute, op, value, nas_identifier) VALUES ('u-${id}', 'Auth-Type', ':=', 'Accept', ${router ? `'${router}'` : 'NULL'})`);
  await seed(`INSERT INTO radreply (username, attribute, op, value, nas_identifier) VALUES ('u-${id}', 'Reply-Message', '=', 'old', NULL)`);
};
await customer('up_ppp', { ip: '10.8.0.9' });
await customer('up_ren');
await customer('up_iso');
await customer('up_radius', { router: 'up_rad' });
await customer('up_nort', { router: null, sub: 'PREPAID' });
await customer('up_static', { type: 'STATIC_IP', ip: '10.8.0.20' });
await customer('up_hot', { type: 'HOTSPOT' });
await customer('up_kind', { ip: '10.8.0.30' });
await customer('up_plain', { sub: 'PREPAID' });
await customer('up_pay', { mode: 'PAYMENT_DATE' });
await seed(`INSERT INTO radacct (acctsessionid, acctuniqueid, username, nasipaddress, acctstarttime, acctstoptime, calledstationid, callingstationid, acctterminatecause, framedipaddress)
  VALUES ('up-s1', 'up-uniq-1', 'u-up_ren', '192.0.2.231', '${old}', '${old}', '', '', '', '10.8.0.1')`);

const future = ['expiredAt'];
const put = (body, note, expect = { status: 200, success: true }, extra = {}) =>
  ({ method: 'PUT', path: '/api/pppoe/users', actor: 'super', body, note, expect, future, ...extra });
const one = (id, body, note, expect = { status: 200, success: true }, extra = {}) =>
  ({ ...put(body, note, expect, extra), path: `/api/pppoe/users/${id}` });

await scenario('ubah: ditolak', [
  { ...put({ id: 'up_ppp' }, 'tanpa sesi', { status: 401 }), actor: undefined },
  put({ name: 'x' }, 'tanpa id', { status: 400 }),
  put({ id: 'up_tidak_ada' }, 'tidak ada', { status: 404 }),
  one('up_tidak_ada', { name: 'x' }, 'tidak ada (per id)', { status: 404 }),
  put({ id: 'up_ppp', username: 'u-up_ren' }, 'nama sudah dipakai', { status: 409 }),
  put({ id: 'up_ppp', profileId: 'tidak_ada' }, 'paket tak dikenal', { status: 404 }),
  put({ id: 'up_ppp', routerId: 'tidak_ada' }, 'router tak dikenal', { status: 404 }),
  put({ id: 'up_ppp', installerId: 'tidak_ada' }, 'instalatur tak dikenal', { status: 400 }),
  put({ id: 'up_ppp', installerId: 'up_gone' }, 'instalatur nonaktif', { status: 400 }),
  put({ id: 'up_ppp', name: 5 }, 'nama bukan teks', { status: 500 }, { statusOnly: true }),
  put({ id: 'up_ppp', subscriptionType: 'LAIN' }, 'jenis tak dikenal', { status: 500 }, { statusOnly: true }),
]);

await scenario('ubah: data biasa', [
  put({ id: 'up_plain', name: 'Nama Baru', phone: '0811', email: 'a@example.test', address: 'Jalan 1', comment: 'catatan', latitude: '-6.25', longitude: 106.5, installerId: 'up_inst', discount: '5000', discountNote: 'promo', followRoad: true, autoRenewal: true, autoIsolationEnabled: false, idCardNumber: '1', idCardPhoto: '/uploads/a.jpg', installationPhotos: ['/uploads/b.jpg'] }, 'semua kolom'),
  put({ id: 'up_plain', email: null, address: '', latitude: '', longitude: null, installerId: '', discount: '', discountNote: '', areaId: '', name: '', phone: '' }, 'dikosongkan'),
  put({ id: 'up_plain', expiredAt: '2027-05-10' }, 'tanggal saja'),
  put({ id: 'up_plain', expiredAt: '2027-05-10T03:00:00.000Z', registeredAt: '2025-02-03T04:05:06.000Z' }, 'tanggal dan jam'),
  put({ id: 'up_plain', billingDay: '40' }, 'tanggal tagih dibatasi'),
  put({ id: 'up_plain', macAddress: ' 4C:5E:0C:01:02:03 ' }, 'mac'),
  put({ id: 'up_plain', macAddress: 'AA:BB:CC:DD:EE:FF' }, 'mac palsu'),
  one('up_plain', { autoRenewal: false }, 'per id'),
]);

await scenario('ubah: tanggal isolir', [
  put({ id: 'up_ppp', name: 'Tetap', expiredAt: '2030-01-01' }, 'DUE_DATE mengikuti tanggal tagih'),
  put({ id: 'up_pay', expiredAt: '2027-06-01', billingDay: 9 }, 'PAYMENT_DATE menyimpan isian'),
  put({ id: 'up_pay', postpaidIsolirMode: 'DUE_DATE' }, 'pindah ke DUE_DATE'),
]);

await scenario('ubah: akun', [
  put({ id: 'up_ppp', [secretColumn]: newSecret }, 'ganti sandi'),
  put({ id: 'up_ren', username: 'u-up_ren2' }, 'ganti nama akun'),
  put({ id: 'up_ren', profileId: 'up_plan2' }, 'ganti paket'),
  put({ id: 'up_iso', status: 'isolated' }, 'isolir'),
  put({ id: 'up_iso', status: 'blocked' }, 'blokir'),
  put({ id: 'up_iso', status: 'active', ipAddress: '10.8.0.44' }, 'aktif lagi dengan IP'),
  put({ id: 'up_iso', ipAddress: null }, 'IP dilepas'),
  put({ id: 'up_radius', forceSyncMikrotik: true }, 'paksa sinkron router radius'),
  put({ id: 'up_nort', status: 'stop' }, 'stop tanpa router'),
  put({ id: 'up_nort', status: 'active', routerId: 'up_local' }, 'diberi router'),
  put({ id: 'up_nort', routerId: null }, 'router dilepas'),
]);

await scenario('ubah: jenis koneksi', [
  put({ id: 'up_static', ipAddress: '10.8.0.21', macAddress: '4C:5E:0C:0A:0B:0C' }, 'IP statis: ganti IP'),
  put({ id: 'up_hot', [secretColumn]: newSecret }, 'hotspot: ganti sandi'),
  put({ id: 'up_kind', connectionType: 'STATIC_IP' }, 'PPPOE ke IP statis'),
  put({ id: 'up_kind', connectionType: 'HOTSPOT' }, 'IP statis ke hotspot'),
  put({ id: 'up_kind', connectionType: 'PPPOE' }, 'hotspot ke PPPOE'),
]);

await compareTables(['pppoe_users', 'radcheck', 'radreply', 'radusergroup', 'radacct', 'external_task', 'activity_logs'],
  { unordered: ['pppoe_users', 'radcheck', 'radreply', 'radusergroup', 'radacct', 'external_task', 'activity_logs'] });
await compareTimes('pppoe_users', 'id', ['expiredAt', 'createdAt'], { where: "id LIKE 'up\\_%'" });
await finish();
