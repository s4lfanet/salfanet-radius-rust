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
mask(/\b[A-HJKMNP-Z2-9]{8}\b/g, '<referral>');

// ── The data ──
await seed(`UPDATE admin_users SET ${secretColumn} = '${bcrypt.hashSync(own, 4)}' WHERE role = 'SUPER_ADMIN'`);
await seed(`UPDATE companies SET customerIdPrefix = 'KC-', baseUrl = 'https://panel.example.test', postpaidIsolirMode = 'PAYMENT_DATE'`);
await seed(`UPDATE nas SET isActive = 0`);
const nas = (id, n, mode, active) => seed(`INSERT INTO nas (id, name, nasname, shortname, ipAddress, username, ${secretColumn}, port, secret, authMode, isActive, createdAt, updatedAt)
  VALUES ('${id}', 'Router ${id}', '192.0.2.${n}', '${id}', '192.0.2.${n}', 'admin', '${made()}', 8728, '${made()}', '${mode}', ${active}, '${old}', '${old}')`);
await nas('cr_local', 221, 'local', 1);
await nas('cr_rad', 222, 'radius', 1);
const plan = (id, unit, value, ppn, mikrotik) => seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, mikrotikProfileName, validityUnit, validityValue, ppnActive, ppnRate)
  VALUES ('${id}', 'Paket ${id}', 175000, '${old}', '${old}', 10, 10, 'grp_${id}', ${mikrotik ? `'${mikrotik}'` : 'NULL'}, '${unit}', ${value}, ${ppn}, 11)`);
await plan('cr_month', 'MONTHS', 1, 0, 'mt-cr');
await plan('cr_tax', 'MONTHS', 1, 1, '');
await plan('cr_days', 'DAYS', 30, 0, '');
await seed(`INSERT INTO pppoe_areas (id, name, isActive, createdAt, updatedAt) VALUES ('cr_area', 'Area CR', 1, '${old}', '${old}')`);
for (const [id, name] of [['cr_t1', 'Teknisi Tertaut'], ['cr_t2', 'Teknisi Senama'], ['cr_t3', 'Teknisi Baru']]) {
  await seed(`INSERT INTO technicians (id, name, phoneNumber, createdAt, updatedAt) VALUES ('${id}', '${name}', '0899-${id}', '${old}', '${old}')`);
}
await seed(`INSERT INTO installers (id, name, isActive, technician_id, createdAt, updatedAt) VALUES
  ('cr_i1', 'Instalatur A', 1, 'cr_t1', '${old}', '${old}'), ('cr_i2', 'Teknisi Senama', 1, NULL, '${old}', '${old}'), ('cr_off', 'Nonaktif', 0, NULL, '${old}', '${old}')`);
await seed(`INSERT INTO pppoe_customers (id, customer_id, name, phone, createdAt, updatedAt) VALUES ('cr_person', 'CR-1', 'Orang Tertaut', '0812000', '${old}', '${old}')`);

const ok = { status: 201, success: true, radiusSynced: true };
const later = ['expiredAt'];
const base = { profileId: 'cr_month', name: 'Pelanggan CR', phone: '08120001', idCardPhoto: '/uploads/ktp.jpg', latitude: '-6.2', longitude: '106.8' };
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
  post({ ...account('u-cr0'), installerId: 'cr_off' }, 'instalatur nonaktif', { status: 400 }),
  post({ ...account('u-cr0'), subscriptionType: 'LAIN' }, 'jenis tak dikenal', broken, { statusOnly: true }),
  post({ ...account('u-cr0'), areaId: 'tidak_ada' }, 'area tak dikenal', broken, { statusOnly: true }),
  post({ ...without(base, 'name'), name: 'x', noPppoeAccount: true }, 'tanpa akun dan tanpa isian sandi', broken, { statusOnly: true }),
]);

await scenario('tambah: akun', [
  post({ ...account('u-cr1'), routerId: 'cr_local', areaId: 'cr_area', email: 'a@example.test', ipAddress: '10.9.0.2' }, 'pascabayar tanpa tagihan'),
  post(account('u-cr1'), 'nama dipakai', { status: 409 }),
  post({ ...account('u-cr2'), routerId: 'cr_rad', billingDay: 40, postpaidIsolirMode: 'DUE_DATE', macAddress: 'AA:BB:CC:DD:EE:FF' }, 'router radius'),
  post({ ...account('u-cr3'), routerId: 'cr_local', connectionType: 'STATIC_IP', ipAddress: '10.9.0.3', macAddress: '4C:5E:0C:01:02:03' }, 'IP statis'),
  post({ ...account('u-cr4'), routerId: 'cr_local', connectionType: 'HOTSPOT', profileId: 'cr_days' }, 'hotspot'),
  post({ ...account('u-cr5'), odp: 'ODP-1', discount: '5000', discountNote: 'promo', installDate: '2026-02-03', followRoad: true, autoIsolationEnabled: false, installationPhotos: ['/uploads/b.jpg'], comment: 'catatan', address: 'Jalan 1', idCardNumber: '1' }, 'semua kolom'),
  post({ ...without(account('u-cr6'), 'name', 'phone'), pppoeCustomerId: 'cr_person' }, 'data dari orang tertaut'),
  post({ ...base, noPppoeAccount: true, [secretColumn]: '', ipAddress: '10.9.0.9' }, 'tanpa akun', { status: 201, success: true, radiusSynced: false }),
  post({ ...account('u-cr7'), pendingApproval: true, routerId: 'cr_local', email: 'b@example.test' }, 'menunggu persetujuan', { status: 201, success: true, radiusSynced: false }),
]);

await scenario('tambah: instalatur dari teknisi', [
  post({ ...account('u-ct1'), registeredByTechnicianId: 'cr_t1' }, 'tertaut'),
  post({ ...account('u-ct2'), registeredByTechnicianId: 'cr_t2' }, 'nama sama'),
  post({ ...account('u-ct3'), registeredByTechnicianId: 'cr_t3' }, 'dibuatkan'),
  post({ ...account('u-ct4'), registeredByTechnicianId: 'cr_t3', installerId: 'cr_i1' }, 'dipilih sendiri'),
]);

const prepaid = (name, extra) => ({ ...account(name), subscriptionType: 'PREPAID', ...extra });
const ago = (days) => new Date(Date.now() - days * 86_400_000).toISOString().slice(0, 10);
await scenario('tambah: tagihan pertama', [
  ...[1, 5, 10, 15, 20, 25, 28].map((day) => post(prepaid(`u-pr${day}`, { firstInvoice: 'prorate', billingDay: day, installationFee: '100000' }), `prorata tanggal ${day}`)),
  post(prepaid('u-pf1', { firstInvoice: 'full' }), 'penuh'),
  post(prepaid('u-pf2', { firstInvoice: 'prorate', profileId: 'cr_days', email: 'c@example.test' }), 'paket harian tidak diprorata'),
  post(prepaid('u-pf3', { firstInvoice: 'prorate', profileId: 'cr_tax', discount: 25000, billingDay: 12 }), 'PPN dan diskon'),
  post(prepaid('u-pf4', { firstInvoice: 'prorate', expiredAt: '2027-09-01T10:00:00.000Z' }), 'tanggal diisi sendiri'),
  post(prepaid('u-pf5', { installationFee: 50000, email: 'd@example.test' }), 'tanpa tagihan pertama'),
  post(prepaid('u-pf6', { firstInvoice: 'prorate', billingDay: 10, registeredAt: ago(3) }), 'terdaftar 3 hari lalu'),
  post(prepaid('u-pf7', { firstInvoice: 'full', registeredAt: ago(200) }), 'terdaftar lama'),
  post({ ...account('u-pp1'), installationFee: 250000, billingDay: 5 }, 'pascabayar: biaya pasang'),
  post({ ...account('u-pp2'), installationFee: 250000, profileId: 'cr_tax', firstInvoice: 'full' }, 'pascabayar: biaya pasang dan PPN'),
  post({ ...account('u-pp3'), firstInvoice: 'full' }, 'pascabayar: tidak ada yang ditagih'),
]);

// ── Approvals ──
const waiting = (id, technician, email) => seed(`INSERT INTO pppoe_users (id, username, ${secretColumn}, name, phone, email, status, approvalStatus, profileId, routerId, areaId, registered_by_technician_id, comment, expiredAt, createdAt, updatedAt)
  VALUES ('${id}', 'u-${id}', '${made()}', 'Calon ${id}', '0813', ${email ? `'${email}'` : 'NULL'}, 'pending_approval', 'pending', 'cr_month', 'cr_local', 'cr_area', ${technician ? `'${technician}'` : 'NULL'}, 'lama', '2027-03-01 16:59:59.999', '2026-01-0${id.slice(-1)} 00:00:00.000', '${old}')`);
await waiting('cr_w1', 'cr_t1', 'w@example.test');
await waiting('cr_w2', 'cr_t2');
await waiting('cr_w3');
const list = (note) => ({ method: 'GET', path: '/api/pppoe/approvals', actor: 'super', note, expect: { status: 200 }, future: later });
// The Rust answer names the package and router only; the legacy one carries the router's login.
const decide = (body, note, expect = { status: 200, success: true }) =>
  ({ method: 'POST', path: '/api/pppoe/approvals', actor: 'super', body, note, expect, future: later, ignore: ['profile', 'router'] });
await scenario('persetujuan', [
  { ...list('tanpa sesi'), actor: undefined, expect: { status: 401 } },
  list('menunggu'),
  decide({}, 'kosong', { status: 400 }),
  decide({ userId: 'cr_w1', action: 'lain' }, 'tindakan tak dikenal', { status: 400 }),
  decide({ userId: 'cr_w1', action: 'reject' }, 'tolak tanpa alasan', { status: 400 }),
  decide({ userId: 'tidak_ada', action: 'approve' }, 'tidak ada', { status: 404 }),
  decide({ userId: 'cr_w1', action: 'approve' }, 'setuju', { status: 200, radiusSynced: true }),
  decide({ userId: 'cr_w1', action: 'approve' }, 'sudah disetujui', { status: 400 }),
  decide({ userId: 'cr_w2', action: 'reject', reason: 'alamat salah' }, 'tolak'),
  list('sisa satu'),
]);

// ── Deleting ──
const customer = async (id, router, type = 'PPPOE') => {
  await seed(`INSERT INTO pppoe_users (id, username, ${secretColumn}, name, phone, status, profileId, routerId, connectionType, ipAddress, macAddress, createdAt, updatedAt)
    VALUES ('${id}', 'u-${id}', '${made()}', 'Hapus ${id}', '0814', 'active', 'cr_month', ${router ? `'${router}'` : 'NULL'}, '${type}', '10.9.1.${id.slice(-1)}', '4C:5E:0C:00:00:0${id.slice(-1)}', '${old}', '${old}')`);
  await seed(`INSERT INTO radcheck (username, attribute, op, value, nas_identifier) VALUES ('u-${id}', 'Auth-Type', ':=', 'Accept', 'lain')`);
  await seed(`INSERT INTO radacct (acctsessionid, acctuniqueid, username, nasipaddress, acctstarttime, acctstoptime, calledstationid, callingstationid, acctterminatecause, framedipaddress)
    VALUES ('${id}-s', '${id}-uniq', 'u-${id}', '192.0.2.221', '${old}', NULL, '', '', '', '10.9.1.1')`);
};
await customer('cr_d1', 'cr_local');
await customer('cr_d2', 'cr_local', 'STATIC_IP');
await customer('cr_d3', 'cr_local', 'HOTSPOT');
await customer('cr_d4', null);
await customer('cr_d5', null, 'STATIC_IP');
await customer('cr_d6', null, 'HOTSPOT');
await seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, dueDate, createdAt, updatedAt) VALUES ('cr_inv', 'INV-CR-1', 'cr_d1', 1000, '${old}', '${old}', '${old}')`);
const remove = (id, body, note, expect = { status: 200, success: true }, actor = 'super') =>
  ({ method: 'DELETE', path: `/api/pppoe/users${id ? `?id=${id}` : ''}`, actor, body, note, expect });
const typed = { confirmPassword: own };
await scenario('hapus', [
  { ...remove('cr_d1', typed, 'tanpa sesi', { status: 401 }), actor: undefined },
  remove(null, typed, 'tanpa id', { status: 400 }),
  remove('cr_d1', {}, 'tanpa sandi', { status: 400 }),
  remove('cr_d1', { confirmPassword: made() }, 'sandi salah', { status: 400 }),
  remove('tidak_ada', typed, 'tidak ada', { status: 404 }),
  ...['cr_d1', 'cr_d2', 'cr_d3', 'cr_d4', 'cr_d5', 'cr_d6'].map((id) => remove(id, typed, id)),
]);

const tables = ['pppoe_users', 'invoices', 'installers', 'radcheck', 'radreply', 'radusergroup', 'radacct', 'external_task', 'activity_logs'];
await compareTables(tables, { unordered: tables });
await compareTimes('pppoe_users', 'username', ['expiredAt', 'createdAt', 'installDate', 'approvedAt'], { where: "username LIKE 'u-%'" });
await compareTimes('invoices', 'customerUsername', ['dueDate'], { where: "customerUsername LIKE 'u-p%'" });
await finish();
