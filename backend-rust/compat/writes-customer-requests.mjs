// Customer tickets, pause requests and the notification bell on both backends, each on its own copy of the database.
// Compared: the responses and the rows left behind. Known gap: the legacy side also pushes to the admin apps and to
// the technicians' browsers; Rust writes only the admin's bell row.
// Node runs with TZ=Asia/Jakarta, so a date-time without an offset means Jakarta time on both sides.
import { compareTables, compareTimes, finish, mask, scenario, seed } from './write-diff.mjs';

mask(/TKT\d{8}/g, '<ticket>');
const DAY = 86_400_000;
const now = Date.now();
const sql = (ms) => new Date(ms).toISOString().replace('T', ' ').slice(0, 23);
const iso = (ms) => new Date(ms).toISOString();
const wib = (ms) => iso(ms + 7 * 3_600_000).slice(0, 23);          // as Dart writes a local time: no offset
const old = sql(now - 200 * DAY);
const later = sql(now + DAY);
const lit = (v) => (v === null || v === undefined ? 'NULL' : `'${typeof v === 'object' ? JSON.stringify(v) : v}'`);

const customer = async (id, o = {}) => {
  await seed(`INSERT INTO pppoe_users (id, username, password, name, phone, email, status, createdAt, updatedAt) VALUES ('${id}', 'u-${id}', 'pw', '${o.name ?? `Pelanggan ${id}`}', '${o.phone ?? `0855${id}`}', ${lit(o.email)}, 'active', '${old}', '${old}')`);
  await session(id, id);
};
const session = (name, user) => seed(`INSERT INTO customer_sessions (id, userId, phone, token, verified, expiresAt, createdAt, updatedAt) VALUES ('rq_s_${name}', '${user}', '0855', 'minta-${name}', 1, '${later}', '${old}', '${old}')`);
await customer('rq_1', { email: 'a@example.invalid', phone: '085500000001' });
await customer('rq_2', { name: '', phone: '085500000002' });
for (const id of ['rq_3', 'rq_4', 'rq_5', 'rq_6', 'rq_7', 'rq_8', 'rq_9']) await customer(id);
await session('hantu', 'rq_hilang');
await seed(`INSERT INTO ticket_categories (id, name, description, color, isActive, createdAt, updatedAt) VALUES ('rq_cat', 'Gangguan RQ', 'Internet mati', '#f00', 1, '${old}', '${old}')`);
const ticket = (id, o) => seed(`INSERT INTO tickets (id, ticketNumber, customerId, customerName, customerPhone, subject, description, categoryId, priority, status, createdAt, updatedAt, resolvedAt, latitude, longitude, attachments, estimatedRepair)
  VALUES ('${id}', 'RQ-${id}', ${lit(o.customer)}, 'X', '${o.phone ?? '0'}', '${o.subject ?? 'Mati'}', 'd', ${lit(o.cat)}, 'HIGH', '${o.status ?? 'OPEN'}', '${sql(o.at)}', '${old}', ${o.resolved ? `'${sql(o.resolved)}'` : 'NULL'}, ${o.lat ?? 'NULL'}, ${o.lng ?? 'NULL'}, ${lit(o.files)}, ${lit(o.eta)})`);
await ticket('rq_t1', { customer: 'rq_1', at: now - 5 * DAY, cat: 'rq_cat', lat: -6.5, lng: 106, files: ['/uploads/a.png'], eta: '2 jam' });
await ticket('rq_t2', { customer: 'rq_1', at: now - 4 * DAY, status: 'RESOLVED', resolved: now - 2 * DAY, subject: 'Lambat' });
await ticket('rq_t3', { customer: null, phone: '085500000001', at: now - 3 * DAY });
await ticket('rq_t4', { customer: 'rq_3', phone: '085500000001', at: now - 2 * DAY });     // same phone, someone else's
await ticket('rq_t5', { customer: 'rq_1', at: now - 90 * DAY, status: 'CLOSED', resolved: now - 1.5 * DAY });
await ticket('rq_t6', { customer: 'rq_1', at: now - 90 * DAY, status: 'CLOSED', resolved: now - 60 * DAY });
const message = (id, t, type, internal, at) => seed(`INSERT INTO ticket_messages (id, ticketId, senderType, senderName, message, isInternal, createdAt) VALUES ('${id}', '${t}', '${type}', 'Teknisi Budi', 'm', ${internal}, '${sql(at)}')`);
await message('rq_m1', 'rq_t1', 'ADMIN', 0, now - 4.5 * DAY);
await message('rq_m2', 'rq_t1', 'ADMIN', 1, now - 4.4 * DAY);
await message('rq_m3', 'rq_t1', 'CUSTOMER', 0, now - 4.3 * DAY);
await message('rq_m4', 'rq_t3', 'TECHNICIAN', 0, now - 1 * DAY);
await message('rq_m5', 'rq_t1', 'STAFF', 0, now - 40 * DAY);

const DATES = ['startDate', 'endDate'];
const call = (method, path, who, body, note, expect, more = {}) => ({ method, path: `/api/customer/${path}`, authorization: who && `Bearer minta-${who}`, body, note, expect, future: DATES, ...more });
const T = ['tickets', 'notifications'];
const make = (body, note, expect, who = 'rq_4', more) => call('POST', 'tickets', who, body, note, expect, more);
const failed = { status: 500, error: 'Failed to create ticket' };
const basic = { subject: 'Internet mati', description: 'Sejak pagi' };
await scenario('tiket', [
  call('GET', 'tickets', '', undefined, 'tanpa token', { status: 401, message: 'Unauthorized' }), call('GET', 'tickets', 'salah', undefined, 'token salah', { status: 401, message: 'Unauthorized' }),
  call('GET', 'tickets', 'hantu', undefined, 'pelanggan dihapus', { status: 404, message: 'User not found' }),
  call('GET', 'tickets', 'rq_1', undefined, 'milik sendiri dan tiket lama lewat nomor', { status: 200, length: 5, '0.id': 'rq_t3', '2.category.color': '#f00', '2._count.messages': 3 }),
  call('GET', 'tickets', 'rq_4', undefined, 'kosong', { status: 200, length: 0 }),
  make(basic, 'tanpa token', { status: 401 }, ''), make(basic, 'pelanggan dihapus', { status: 404 }, 'hantu'),
  make('{', 'JSON rusak', failed), make('null', 'null', failed), make({}, 'kosong', { status: 400, error: 'Subject and description are required' }), make({ subject: 'x', description: '' }, 'tanpa uraian', { status: 400 }), make('[1]', 'larik', { status: 400 }),
  make({ subject: 5, description: 'x' }, 'judul angka', failed), make({ ...basic, description: ['x'] }, 'uraian larik', failed), make({ ...basic, subject: 'x'.repeat(192) }, 'judul terlalu panjang', failed),
  make({ ...basic, categoryId: 'tidak_ada' }, 'kategori asing', failed), make({ ...basic, categoryId: 5 }, 'kategori angka', failed), make({ ...basic, priority: 5 }, 'prioritas angka', failed), make({ ...basic, locationTag: 5 }, 'lokasi angka', failed),
  make(basic, 'paling sederhana', { status: 201, priority: 'MEDIUM', category: null }),
  make({ ...basic, subject: 'Lengkap', categoryId: 'rq_cat', priority: 'URGENT', latitude: -6.2, longitude: 106, locationTag: 'Rumah', attachments: ['/uploads/1.png', '/uploads/2.png'] }, 'lengkap', { status: 201, 'category.id': 'rq_cat', longitude: 106 }, 'rq_1'),
  make({ ...basic, subject: 'Teks', latitude: ' -6.25abc', longitude: '1.0650e2', attachments: '["a"]' }, 'koordinat teks', { status: 201, latitude: -6.25, longitude: 106.5 }),
  make({ ...basic, subject: 'Nol', latitude: 0, longitude: '0', attachments: [] }, 'koordinat nol, lampiran kosong', { status: 201, latitude: null, longitude: 0, attachments: null }),
  make({ ...basic, subject: 'Ngawur', latitude: 'abc', longitude: true, attachments: { a: 1 }, categoryId: '', priority: '' }, 'koordinat bukan angka', { status: 201, latitude: null }),
  make({ ...basic, subject: 'Tanpa nama' }, 'pelanggan tanpa nama', { status: 201, customerName: 'Customer' }, 'rq_2'),
]);
await compareTables(T);

const S = ['suspend_requests', 'notifications'];
const ask = (body, note, expect, who = 'rq_1', more) => call('POST', 'suspend-request', who, body, note, expect, more);
const from = now + 3 * DAY;
const span = (days, extra = {}) => ({ startDate: iso(from), endDate: iso(from + days * DAY), ...extra });
const crash = { statusOnly: true };
await scenario('suspend', [
  call('GET', 'suspend-request', '', undefined, 'tanpa token', { status: 401 }), call('GET', 'suspend-request', 'rq_1', undefined, 'belum ada', { status: 200, data: null }),
  ask(span(5), 'tanpa token', { status: 401 }, ''), ask('{', 'JSON rusak', { status: 500 }, 'rq_1', crash), ask('null', 'null', { status: 500 }, 'rq_1', crash),
  ask({}, 'kosong', { status: 400, message: 'startDate dan endDate wajib diisi' }), ask({ startDate: iso(from) }, 'tanpa akhir', { status: 400 }),
  ask({ startDate: 'besok', endDate: iso(from) }, 'tanggal rusak', { status: 400, message: 'Format tanggal tidak valid' }), ask({ startDate: iso(from), endDate: {} }, 'tanggal objek', { status: 400, message: 'Format tanggal tidak valid' }),
  ask({ startDate: iso(now - DAY), endDate: iso(from) }, 'mulai lampau', { status: 400, message: 'Tanggal mulai tidak boleh di masa lalu' }), ask({ startDate: wib(now - 3_600_000), endDate: iso(from) }, 'sejam lalu, waktu setempat', { status: 400, message: 'Tanggal mulai tidak boleh di masa lalu' }),
  ask({ startDate: iso(from), endDate: iso(from) }, 'akhir sama', { status: 400, message: 'Tanggal selesai harus setelah tanggal mulai' }),
  ask({ startDate: iso(from), endDate: iso(from + 90 * DAY + 1) }, 'lebih dari 90 hari', { status: 400, message: 'Maksimum suspend 90 hari' }),
  ask(span(5, { reason: 5 }), 'alasan angka', { status: 500 }, 'rq_1', crash), ask(span(5, { reason: false }), 'alasan false', { status: 500 }, 'rq_1', crash), ask(span(5), 'pelanggan dihapus', { status: 500 }, 'hantu', crash),
  ask(span(90, { reason: '  mudik  ' }), 'tepat 90 hari', { status: 201, 'data.reason': 'mudik' }), ask(span(5), 'sudah ada yang menunggu', { status: 409, message: 'Anda sudah memiliki permintaan suspend yang menunggu persetujuan' }),
  call('GET', 'suspend-request', 'rq_1', undefined, 'yang terbaru', { status: 200, 'data.status': 'PENDING' }),
  ask({ startDate: wib(from), endDate: wib(from + 2 * DAY), reason: 'é'.repeat(100) }, 'waktu setempat, alasan panjang', { status: 201 }, 'rq_2'),
  ask({ startDate: iso(from).slice(0, 10), endDate: from + 9 * DAY, reason: '   ' }, 'tanggal saja dan angka, alasan kosong', { status: 201, 'data.reason': null }, 'rq_5'),
]);
await compareTables(S);
await compareTimes('suspend_requests', 'userId', ['startDate', 'endDate', 'updatedAt'], { where: "userId LIKE 'rq\\_%'", tolerance: 1000 });
const pause = (id, user, status) => seed(`INSERT INTO suspend_requests (id, userId, status, startDate, endDate, requestedAt, updatedAt) VALUES ('${id}', '${user}', '${status}', '${later}', '${later}', '${old}', '${old}')`);
await pause('rq_p1', 'rq_6', 'PENDING');
await pause('rq_p2', 'rq_7', 'APPROVED');
await pause('rq_p3', 'rq_8', 'REJECTED');
const cancel = (query, who, note, expect) => call('DELETE', `suspend-request${query}`, who, undefined, note, expect);
await scenario('suspend', [
  ask(span(5), 'sudah disetujui', { status: 409, message: 'Anda sudah memiliki suspend yang disetujui' }, 'rq_7'), ask(span(5), 'yang lama ditolak: boleh lagi', { status: 201 }, 'rq_8'),
  cancel('?id=rq_p1', '', 'batal tanpa token', { status: 401 }), cancel('', 'rq_6', 'batal tanpa id', { status: 400, message: 'ID diperlukan' }), cancel('?id=nope', 'rq_6', 'batal, tidak ada', { status: 404 }),
  cancel('?id=rq_p1', 'rq_7', 'batal milik orang lain', { status: 404 }), cancel('?id=rq_p2', 'rq_7', 'batal yang disetujui', { status: 400, message: 'Hanya permintaan PENDING yang bisa dibatalkan' }),
  cancel('?id=rq_p1', 'rq_6', 'batal', { status: 200 }), cancel('?id=rq_p1', 'rq_6', 'batal lagi', { status: 400 }),
]);
await compareTables(S);

// The bell: one of each kind of event for rq_1, and what must stay out.
let n = 0;
const invoice = (id, o) => { n++; return seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, invoiceType, dueDate, paidAt, additionalFees, createdAt, updatedAt, addonAmount) VALUES ('${id}', 'CREQ-${n}', '${o.user ?? 'rq_1'}', ${o.amount ?? 1250000}, '${o.status ?? 'PAID'}', 'MONTHLY', '${old}', ${o.at ? `'${sql(o.at)}'` : 'NULL'}, ${lit(o.fees)}, '${old}', '${old}', 0)`); };
await invoice('rq_i1', { at: now - 6 * DAY });
await invoice('rq_i2', { at: now - 7 * DAY, fees: { items: [{ metadata: { type: 'package_upgrade', newPackageName: 'Cepat' } }] } });
await invoice('rq_i3', { at: now - 8 * DAY, fees: { items: [{ metadata: { type: 'package_change' } }] } });
await invoice('rq_i4', { at: now - 45 * DAY });
await invoice('rq_i5', { status: 'PENDING', amount: 500 });
await invoice('rq_i6', { user: 'rq_3', at: now - DAY });
for (let i = 0; i < 12; i++) await invoice(`rq_x${i}`, { user: 'rq_9', at: now - (i + 1) * 3_600_000 });
const manual = (id, inv, status, at, reason) => seed(`INSERT INTO manual_payments (id, userId, invoiceId, amount, paymentDate, bankName, accountName, status, approvedAt, rejectionReason, createdAt, updatedAt) VALUES ('${id}', 'rq_1', '${inv}', 1, '${old}', 'BCA', 'B', '${status}', '${sql(at)}', ${lit(reason)}, '${old}', '${old}')`);
await manual('rq_mp1', 'rq_i5', 'REJECTED', now - 9 * DAY, 'buram');
await manual('rq_mp2', 'rq_i5', 'REJECTED', now - 10 * DAY);
await manual('rq_mp3', 'rq_i5', 'APPROVED', now - 11 * DAY);
await manual('rq_mp4', 'rq_i1', 'APPROVED', now - 6 * DAY);             // its invoice is already in the list
const notice = (id, title, at, url) => seed(`INSERT INTO customer_app_notices (id, userId, title, body, url, createdAt) VALUES ('${id}', 'rq_1', '${title}', 'Isi ${id}', ${lit(url)}, '${sql(at)}')`);
await notice('rq_n1', '📢 Info: libur', now - 12 * DAY);
await notice('rq_n2', '🎉🎉', now - 13 * DAY);
await notice('rq_n3', '💳 Tagihan ganti paket', now - 14 * DAY, '/customer/invoices');
await notice('rq_n4', '✅ Pembayaran Berhasil', now - 15 * DAY);
await notice('rq_n5', 'Kabar', now - 16 * DAY, '/customer/tickets/1');
await notice('rq_n6', 'Tagihan baru', now - 6 * DAY);                       // same instant as rq_i1
const bell = (query, who, note, expect, more) => call('GET', `notifications${query}`, who, undefined, note, expect, more);
const read = (body, note, expect, who = 'rq_1', more) => call('PATCH', 'notifications', who, body, note, expect, more);
await scenario('notifikasi', [
  bell('', '', 'tanpa token', { status: 401, error: 'Unauthorized' }), bell('', 'hantu', 'pelanggan dihapus', { status: 401 }),
  bell('', 'rq_1', '30 hari', { status: 200, 'events.length': 13, unreadCount: 13, 'events.0.type': 'ticket_resolved' }), bell('', 'rq_4', 'kosong', { status: 200, 'events.length': 0, unreadCount: 0 }), bell('', 'rq_9', 'paling banyak 10 tagihan', { status: 200, 'events.length': 10 }),
  bell(`?since=${encodeURIComponent(iso(now - 60 * DAY))}`, 'rq_1', 'sejak 60 hari', { status: 200 }), bell(`?since=${wib(now - 6 * DAY - 3_600_000)}`, 'rq_1', 'sejak, waktu setempat', { status: 200 }), bell('?since=', 'rq_1', 'since kosong', { status: 200, 'events.length': 13 }),
  bell('?since=kemarin', 'rq_1', 'since rusak', { status: 500 }, crash),
  read({ eventKeys: ['x'] }, 'baca tanpa token', { status: 401 }, ''), read('{', 'JSON rusak', { status: 500, error: 'Internal server error' }), read('null', 'null', { status: 500 }),
  ...[{}, { eventKeys: [] }, { eventKeys: 'x' }, { eventKeys: null }].map((b) => read(b, JSON.stringify(b), { status: 400, error: 'eventKeys required' })), read({ eventKeys: ['rq_a', 5] }, 'satu bukan teks: tidak ada yang tersimpan', { status: 500 }),
  read({ eventKeys: ['paid-rq_i1', 'notice-rq_n1', 'paid-rq_i1'] }, 'dua kunci, satu ganda', { status: 200, marked: 3 }), read({ eventKeys: ['paid-rq_i1'] }, 'lagi', { status: 200, marked: 1 }),
  bell('', 'rq_1', 'sesudah dibaca', { status: 200, unreadCount: 11 }),
]);
await compareTables(['customer_notification_reads']);
await finish();
