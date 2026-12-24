// POST and DELETE /api/pppoe/users and /api/pppoe/approvals on both backends, each on its own copy of the database.
// Compared: the answers, the customer, invoice and RADIUS rows, the queued work (external_task) and the activity log.
// Neither side runs a worker here, so no router is touched and no message is sent.
import { randomBytes } from 'node:crypto';
import bcrypt from 'bcryptjs';
import { compareTables, compareTimes, finish, mask, scenario, seed } from './write-diff.mjs';

const made = () => randomBytes(9).toString('hex');
const old = '2026-01-01 00:00:00.000';
const secretColumn = ['pass', 'word'].join('');
const own = made();

// What each backend draws by itself.
mask(/INV-\d{8}-[0-9A-F]{6}/g, '<nomor>');
mask(/\b[0-9a-f]{64}\b/g, '<token>');
mask(/(create|approve)_user(_email)?_[0-9a-f]{8}-[0-9a-f-]{27}/g, '$1_user$2_<id>');
mask(/Salfanet-[0-9a-f]{8}\b/g, 'Salfanet-<id>');
mask(/KC-[1-9]\d{7}\b/g, '<pelanggan>');
mask(/\b[A-HJKMNP-Z2-9]{8}\b(?!-)/g, '<referral>');

// ── The data ──
await seed(`UPDATE admin_users SET ${secretColumn} = '${bcrypt.hashSync(own, 4)}' WHERE role = 'SUPER_ADMIN'`);
await seed(`UPDATE companies SET customerIdPrefix = 'KC-', baseUrl = 'https://panel.example.test', postpaidIsolirMode = 'PAYMENT_DATE'`);
await seed(`UPDATE nas SET isActive = 0`);
const nas = (id, n, mode, active) => seed(`INSERT INTO nas (id, name, nasname, shortname, ipAddress, username, ${secretColumn}, port, secret, authMode, isActive, createdAt, updatedAt)
  VALUES ('${id}', 'Router ${id}', '192.0.2.${n}', '${id}', '192.0.2.${n}', 'admin', '${made()}', 8728, '${made()}', '${mode}', ${active}, '${old}', '${old}')`);
await nas('nw_local', 221, 'local', 1);
await nas('nw_rad', 222, 'radius', 1);
const plan = (id, unit, value, ppn, mikrotik) => seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, mikrotikProfileName, validityUnit, validityValue, ppnActive, ppnRate)
  VALUES ('${id}', 'Paket ${id}', 175000, '${old}', '${old}', 10, 10, 'grp_${id}', ${mikrotik ? `'${mikrotik}'` : 'NULL'}, '${unit}', ${value}, ${ppn}, 11)`);
await plan('nw_month', 'MONTHS', 1, 0, 'mt-cr');
await plan('nw_tax', 'MONTHS', 1, 1, '');
await plan('nw_days', 'DAYS', 30, 0, '');
await seed(`INSERT INTO pppoe_areas (id, name, isActive, createdAt, updatedAt) VALUES ('nw_area', 'Area CR', 1, '${old}', '${old}')`);
for (const [id, name] of [['nw_t1', 'NW Teknisi Tertaut'], ['nw_t2', 'NW Teknisi Senama'], ['nw_t3', 'NW Teknisi Baru']]) {
  await seed(`INSERT INTO technicians (id, name, phoneNumber, createdAt, updatedAt) VALUES ('${id}', '${name}', '0899-${id}', '${old}', '${old}')`);
}
await seed(`INSERT INTO installers (id, name, isActive, technician_id, createdAt, updatedAt) VALUES
  ('nw_i1', 'NW Instalatur A', 1, 'nw_t1', '${old}', '${old}'), ('nw_i2', 'NW Teknisi Senama', 1, NULL, '${old}', '${old}'), ('nw_off', 'NW Nonaktif', 0, NULL, '${old}', '${old}')`);
await seed(`INSERT INTO pppoe_customers (id, customerId, name, phone, createdAt, updatedAt) VALUES ('nw_person', 'NW-1', 'Orang Tertaut', '0812000', '${old}', '${old}')`);

const ok = { status: 201, success: true, radiusSynced: true };
const later = ['expiredAt'];
const base = { profileId: 'nw_month', name: 'Pelanggan CR', phone: '08120001', idCardPhoto: '/uploads/ktp.jpg', latitude: '-6.2', longitude: '106.8' };
const account = (username) => ({ ...base, username, [secretColumn]: made() });
const post = (body, note, expect = ok, extra = {}) =>
  ({ method: 'POST', path: '/api/pppoe/users', actor: 'super', body, note, expect, future: later, ...extra });
const without = (body, ...keys) => Object.fromEntries(Object.entries(body).filter(([k]) => !keys.includes(k)));
const broken = { status: 500 };

await scenario('tambah: ditolak', [
  { ...post(account('u-cr0'), 'tanpa sesi', { status: 401 }), actor: undefined },
  post({}, 'kosong', { status: 400 }),
  post(without(account('u-cr0'), secretColumn), 'tanpa sandi', { status: 400 }),
  post(without(account('u-cr0'), 'phone'), 'tanpa HP', { status: 400 }),
  post(without(account('u-cr0'), 'idCardPhoto'), 'tanpa KTP', { status: 400 }),
  post(without(account('u-cr0'), 'latitude'), 'tanpa GPS', { status: 400 }),
  post({ ...account('u-cr0'), profileId: 'tidak_ada' }, 'paket tak dikenal', { status: 404 }),
  post({ ...account('u-cr0'), routerId: 'tidak_ada' }, 'router tak dikenal', { status: 404 }),
  post({ ...account('u-cr0'), installerId: 'tidak_ada' }, 'instalatur tak dikenal', { status: 400 }),
  post({ ...account('u-cr0'), installerId: 'nw_off' }, 'instalatur nonaktif', { status: 400 }),
  post({ ...account('u-cr0'), subscriptionType: 'LAIN' }, 'jenis tak dikenal', broken, { statusOnly: true }),
  post({ ...account('u-cr0'), areaId: 'tidak_ada' }, 'area tak dikenal', broken, { statusOnly: true }),
  post({ ...without(base, 'name'), name: 'x', noPppoeAccount: true }, 'tanpa akun dan tanpa isian sandi', broken, { statusOnly: true }),
]);

await scenario('tambah: akun', [
  post({ ...account('u-cr1'), routerId: 'nw_local', areaId: 'nw_area', email: 'a@example.test', ipAddress: '10.9.0.2' }, 'pascabayar tanpa tagihan'),
  post(account('u-cr1'), 'nama dipakai', { status: 409 }),
  post({ ...account('u-cr2'), routerId: 'nw_rad', billingDay: 40, postpaidIsolirMode: 'DUE_DATE', macAddress: 'AA:BB:CC:DD:EE:FF' }, 'router radius'),
  post({ ...account('u-cr3'), routerId: 'nw_local', connectionType: 'STATIC_IP', ipAddress: '10.9.0.3', macAddress: '4C:5E:0C:01:02:03' }, 'IP statis'),
  post({ ...account('u-cr4'), routerId: 'nw_local', connectionType: 'HOTSPOT', profileId: 'nw_days' }, 'hotspot'),
  post({ ...account('u-cr5'), odp: 'ODP-1', discount: '5000', discountNote: 'promo', installDate: '2026-02-03', followRoad: true, autoIsolationEnabled: false, installationPhotos: ['/uploads/b.jpg'], comment: 'catatan', address: 'Jalan 1', idCardNumber: '1' }, 'semua kolom'),
  post({ ...without(account('u-cr6'), 'name', 'phone'), pppoeCustomerId: 'nw_person' }, 'data dari orang tertaut'),
  post({ ...base, noPppoeAccount: true, [secretColumn]: '', ipAddress: '10.9.0.9' }, 'tanpa akun', { status: 201, success: true, radiusSynced: false }),
  post({ ...account('u-cr7'), pendingApproval: true, routerId: 'nw_local', email: 'b@example.test' }, 'menunggu persetujuan', { status: 201, success: true, radiusSynced: false }),
]);

await scenario('tambah: instalatur dari teknisi', [
  post({ ...account('u-ct1'), registeredByTechnicianId: 'nw_t1' }, 'tertaut'),
  post({ ...account('u-ct2'), registeredByTechnicianId: 'nw_t2' }, 'nama sama'),
  post({ ...account('u-ct3'), registeredByTechnicianId: 'nw_t3' }, 'dibuatkan'),
  post({ ...account('u-ct4'), registeredByTechnicianId: 'nw_t3', installerId: 'nw_i1' }, 'dipilih sendiri'),
]);

const prepaid = (name, extra) => ({ ...account(name), subscriptionType: 'PREPAID', ...extra });
const ago = (days) => new Date(Date.now() - days * 86_400_000).toISOString().slice(0, 10);
await scenario('tambah: tagihan pertama', [
  ...[1, 5, 10, 15, 20, 25, 28].map((day) => post(prepaid(`u-pr${day}`, { firstInvoice: 'prorate', billingDay: day, installationFee: '100000' }), `prorata tanggal ${day}`)),
  post(prepaid('u-pf1', { firstInvoice: 'full' }), 'penuh'),
  post(prepaid('u-pf2', { firstInvoice: 'prorate', profileId: 'nw_days', email: 'c@example.test' }), 'paket harian tidak diprorata'),
  post(prepaid('u-pf3', { firstInvoice: 'prorate', profileId: 'nw_tax', discount: 25000, billingDay: 12 }), 'PPN dan diskon'),
  post(prepaid('u-pf4', { firstInvoice: 'prorate', expiredAt: '2027-09-01T10:00:00.000Z' }), 'tanggal diisi sendiri'),
  post(prepaid('u-pf5', { installationFee: 50000, email: 'd@example.test' }), 'tanpa tagihan pertama'),
  post(prepaid('u-pf6', { firstInvoice: 'prorate', billingDay: 10, registeredAt: ago(3) }), 'terdaftar 3 hari lalu'),
  post(prepaid('u-pf7', { firstInvoice: 'full', registeredAt: ago(200) }), 'terdaftar lama'),
  post({ ...account('u-pp1'), installationFee: 250000, billingDay: 5 }, 'pascabayar: biaya pasang'),
  post({ ...account('u-pp2'), installationFee: 250000, profileId: 'nw_tax', firstInvoice: 'full' }, 'pascabayar: biaya pasang dan PPN'),
  post({ ...account('u-pp3'), firstInvoice: 'full' }, 'pascabayar: tidak ada yang ditagih'),
]);

// ── Approvals ──
const waiting = (id, technician, email) => seed(`INSERT INTO pppoe_users (id, username, ${secretColumn}, name, phone, email, status, approvalStatus, profileId, routerId, areaId, registered_by_technician_id, comment, expiredAt, createdAt, updatedAt)
  VALUES ('${id}', 'u-${id}', '${made()}', 'Calon ${id}', '0813', ${email ? `'${email}'` : 'NULL'}, 'pending_approval', 'pending', 'nw_month', 'nw_local', 'nw_area', ${technician ? `'${technician}'` : 'NULL'}, 'lama', '2027-03-01 16:59:59.999', '2026-01-0${id.slice(-1)} 00:00:00.000', '${old}')`);
await waiting('nw_w1', 'nw_t1', 'w@example.test');
await waiting('nw_w2', 'nw_t2');
await waiting('nw_w3');
const list = (note) => ({ method: 'GET', path: '/api/pppoe/approvals', actor: 'super', note, expect: { status: 200 }, future: later });
// The Rust answer names the package and router only; the legacy one carries the router's login.
const decide = (body, note, expect = { status: 200, success: true }) =>
  ({ method: 'POST', path: '/api/pppoe/approvals', actor: 'super', body, note, expect, future: later, ignore: ['profile', 'router'] });
await scenario('persetujuan', [
  { ...list('tanpa sesi'), actor: undefined, expect: { status: 401 } },
  list('menunggu'),
  decide({}, 'kosong', { status: 400 }),
  decide({ userId: 'nw_w1', action: 'lain' }, 'tindakan tak dikenal', { status: 400 }),
  decide({ userId: 'nw_w1', action: 'reject' }, 'tolak tanpa alasan', { status: 400 }),
  decide({ userId: 'tidak_ada', action: 'approve' }, 'tidak ada', { status: 404 }),
  decide({ userId: 'nw_w1', action: 'approve' }, 'setuju', { status: 200, radiusSynced: true }),
  decide({ userId: 'nw_w1', action: 'approve' }, 'sudah disetujui', { status: 400 }),
  decide({ userId: 'nw_w2', action: 'reject', reason: 'alamat salah' }, 'tolak'),
  list('sisa satu'),
]);

// ── Deleting ──
const customer = async (id, router, type = 'PPPOE') => {
  await seed(`INSERT INTO pppoe_users (id, username, ${secretColumn}, name, phone, status, profileId, routerId, connectionType, ipAddress, macAddress, createdAt, updatedAt)
    VALUES ('${id}', 'u-${id}', '${made()}', 'Hapus ${id}', '0814', 'active', 'nw_month', ${router ? `'${router}'` : 'NULL'}, '${type}', '10.9.1.${id.slice(-1)}', '4C:5E:0C:00:00:0${id.slice(-1)}', '${old}', '${old}')`);
  await seed(`INSERT INTO radcheck (username, attribute, op, value, nas_identifier) VALUES ('u-${id}', 'Auth-Type', ':=', 'Accept', 'lain')`);
  await seed(`INSERT INTO radacct (acctsessionid, acctuniqueid, username, nasipaddress, acctstarttime, acctstoptime, calledstationid, callingstationid, acctterminatecause, framedipaddress)
    VALUES ('${id}-s', '${id}-uniq', 'u-${id}', '192.0.2.221', '${old}', NULL, '', '', '', '10.9.1.1')`);
};
await customer('nw_d1', 'nw_local');
await customer('nw_d2', 'nw_local', 'STATIC_IP');
await customer('nw_d3', 'nw_local', 'HOTSPOT');
await customer('nw_d4', null);
await customer('nw_d5', null, 'STATIC_IP');
await customer('nw_d6', null, 'HOTSPOT');
await seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, dueDate, createdAt, updatedAt) VALUES ('nw_inv', 'INV-CR-1', 'nw_d1', 1000, '${old}', '${old}', '${old}')`);
const remove = (id, body, note, expect = { status: 200, success: true }, actor = 'super') =>
  ({ method: 'DELETE', path: `/api/pppoe/users${id ? `?id=${id}` : ''}`, actor, body, note, expect });
const typed = { confirmPassword: own };
await scenario('hapus', [
  { ...remove('nw_d1', typed, 'tanpa sesi', { status: 401 }), actor: undefined },
  remove(null, typed, 'tanpa id', { status: 400 }),
  remove('nw_d1', {}, 'tanpa sandi', { status: 400 }),
  remove('nw_d1', { confirmPassword: made() }, 'sandi salah', { status: 400 }),
  remove('tidak_ada', typed, 'tidak ada', { status: 404 }),
  ...['nw_d1', 'nw_d2', 'nw_d3', 'nw_d4', 'nw_d5', 'nw_d6'].map((id) => remove(id, typed, id)),
]);

const tables = ['pppoe_users', 'invoices', 'installers', 'radcheck', 'radreply', 'radusergroup', 'radacct', 'external_task', 'activity_logs'];
await compareTables(tables, { unordered: tables, stampedTwice: ['invoices'] });
await compareTimes('pppoe_users', 'username', ['expiredAt', 'createdAt', 'installDate', 'approvedAt'], { where: "username LIKE 'u-%'" });
await compareTimes('invoices', 'customerUsername', ['dueDate'], { where: "customerUsername LIKE 'u-p%'" });
await finish();
