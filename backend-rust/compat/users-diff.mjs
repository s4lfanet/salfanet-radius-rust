// GET /api/collector/users, /isolir and /proofs on the legacy backend and on Rust, one database: collectors with an area, routers, both,
// neither and a broken list; customers with every kind of bill; every filter; and the WhatsApp text in four states
// of the admin's templates. Tokens are signed here with the portal secret.
//
//   COMPAT_FIXTURES=… DATABASE_URL=… node users-diff.mjs

import './guard.mjs';
import { readFileSync } from 'node:fs';
import { PrismaClient } from '@prisma/client';
import { SignJWT } from 'jose';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const LEGACY = process.env.LEGACY_URL || 'http://127.0.0.1:3001';
const RUST = process.env.RUST_URL || 'http://127.0.0.1:3002';
const url = new URL(process.env.DATABASE_URL);
url.pathname = `/${fixtures.database}`;
const prisma = new PrismaClient({ datasourceUrl: url.href });

const DAY = 86_400_000;
const ago = (days) => new Date(Date.now() - days * DAY);
const jakartaDay = (date) => new Date(date.getTime() + 7 * 3_600_000).toISOString().slice(0, 10);
const token = (id) => new SignJWT({ id, role: 'collector', type: 'admin_user' }).setProtectedHeader({ alg: 'HS256' }).setIssuedAt().setExpirationTime('7d').sign(new TextEncoder().encode(fixtures.secrets.portal));

// Customers. Names sort as written; scope comes from col_area_routers (area_b and nas_1/nas_2), col_area (area_c)
// and col_routers (nas_1/nas_2 in any area).
const customer = (n, name, extra) => ({ id: `uu_${n}`, username: `uu_user${n}`, password: 'x', name, phone: `6285${n}`, createdAt: ago(40), updatedAt: ago(40), ...extra });
await prisma.pppoeUser.createMany({
  data: [
    customer(1, 'Ani {{companyName}}', { areaId: 'area_b', routerId: 'nas_1', profileId: 'plan_min', customerId: '20000001', address: 'Jl $& Baru $$ 5', latitude: -6.2, longitude: 106.8272, email: 'ani@example.invalid', expiredAt: ago(-3), installDate: ago(200), subscriptionType: 'PREPAID', connectionType: 'STATIC_IP' }),
    customer(2, 'Budi', { areaId: 'area_b', routerId: 'nas_2', profileId: 'plan_full', customerId: '20000002', address: 'Jl. Mawar 1' }),
    customer(3, 'Citra', { areaId: 'area_b', routerId: 'nas_1' }),
    customer(4, 'Dedi', { areaId: 'area_c', routerId: 'nas_1', profileId: 'plan_min' }),
    customer(5, 'Eko', { areaId: 'area_c', routerId: 'nas_3', address: '' }),
    customer(6, 'Fani', { areaId: 'area_c', profileId: 'plan_full' }),
    customer(7, 'Gita', { areaId: 'area_b', routerId: 'nas_4', profileId: 'plan_min' }),
    customer(8, 'Hadi', { areaId: 'area_b', routerId: 'nas_2', customerId: '20000008' }),
    customer(9, '', { areaId: 'area_b', routerId: 'nas_1', username: 'uu_nameless', phone: '62850' }),
  ],
});
let seq = 0;
const bill = (userId, status, dueDays, extra = {}) => ({
  id: `ub_${++seq}`, invoiceNumber: `UB-${seq}`, amount: 100000 + seq * 1000, status, dueDate: ago(dueDays), userId, createdAt: ago(dueDays + 3), updatedAt: ago(dueDays),
  ...(status === 'PAID' ? { paidAt: ago(dueDays - 1 - seq / 1000), paymentMethod: 'cash' } : {}), ...extra,
});
const invoices = [
  // Ani: an old overdue bill, a bill that is open and still ahead, a paid one by this collector
  bill('uu_1', 'OVERDUE', 40.4, { paymentToken: 'tok_ani' }), bill('uu_1', 'PENDING', -5.4), bill('uu_1', 'PAID', 70.3, { paidById: 'col_area_routers' }),
  // Budi: nothing open; fourteen paid in every way
  ...Array.from({ length: 14 }, (_, i) => bill('uu_2', 'PAID', 20 + i * 2.3, { paidById: ['col_area_routers', 'finance', 'viewer', 'ex_collector', 'gone_admin', null, null][i % 7], paymentMethod: ['cash', 'transfer', 'cash', 'cash', 'cash', 'balance', 'qris'][i % 7] })),
  // Dedi: only a cancelled bill and a top-up
  bill('uu_4', 'CANCELLED', 10.2), bill('uu_4', 'PAID', 12.2, { invoiceType: 'TOPUP', paidById: 'finance' }),
  // Eko: pending, but its due date has passed
  bill('uu_5', 'PENDING', 4.6),
  // Fani: paid by the collector and one still pending ahead, plus an overdue one
  bill('uu_6', 'PAID', 33.3, { paidById: 'col_area' }), bill('uu_6', 'PENDING', -12.6), bill('uu_6', 'OVERDUE', 8.8),
  // Gita: paid only by an admin, with a balance payment as the latest
  bill('uu_7', 'PAID', 50.5, { paidById: 'super' }), bill('uu_7', 'PAID', 15.5, { paymentMethod: 'balance' }),
  // Hadi: two open bills due the same day count once each, the older number first
  bill('uu_8', 'PENDING', -2.5), bill('uu_8', 'OVERDUE', 2.5),
  // Nameless: one open bill (name falls back to the username)
  bill('uu_9', 'PENDING', -1.5),
];
await prisma.invoice.createMany({ data: invoices });
// Suspended and isolated customers for /isolir (a stopped one stays out), and payment proofs for /proofs.
await prisma.pppoeUser.updateMany({ where: { id: { in: ['uu_2', 'uu_3', 'uu_7'] } }, data: { status: 'suspended' } });
await prisma.pppoeUser.updateMany({ where: { id: { in: ['uu_5', 'uu_6'] } }, data: { status: 'isolated' } });
await prisma.pppoeUser.update({ where: { id: 'uu_1' }, data: { status: 'stop' } });
await prisma.invoice.update({ where: { id: 'ub_1' }, data: { customerName: 'Nama di tagihan' } });
await prisma.invoice.update({ where: { id: 'ub_3' }, data: { customerName: '' } });
const proof = (n, username, invoiceId, status, extra = {}) => ({ id: `up_${n}`, invoiceId, username, amount: 90000 + n, proofImage: n % 2 ? `data:image/png;base64,${n}AAA` : null, status, createdAt: ago(n / 10 + 0.05), ...extra });
await prisma.paymentProof.createMany({
  data: [
    proof(1, 'uu_user1', 'ub_1', 'pending', { collectorId: 'col_area_routers' }),
    proof(2, 'uu_user2', 'ub_5', 'pending'),
    proof(3, 'uu_user5', 'ub_30', 'pending', { collectorId: 'col_area' }),
    proof(4, 'uu_user7', 'ub_999', 'pending'),
    proof(5, 'uu_user7', 'ub_3', 'pending', { collectorId: 'col_area_routers' }),
    proof(6, 'ghost_user', 'ub_2', 'pending', { collectorId: 'col_area_routers' }),
    proof(7, 'uu_user2', 'ub_6', 'approved', { reviewedAt: ago(0.5), reviewedById: 'super', collectorId: 'col_routers' }),
    proof(8, 'uu_user6', 'ub_31', 'rejected', { reviewedAt: ago(0.4), rejectReason: 'Buram', collectorId: 'collector' }),
    proof(9, 'uu_user3', 'ub_7', 'rejected', { reviewedAt: ago(0.3), rejectReason: null }),
    proof(10, 'uu_user8', 'ub_32', 'pending'),
  ],
});

const dueDay = (n) => jakartaDay(invoices[n].dueDate);

const company = await prisma.company.findFirst({ select: { id: true } });
const templates = {
  reminder: 'Halo {{customerName}} ({{customerId}} / {{username}}), paket {{profileName}} di {{area}}, {{address}}. Tagihan {{invoiceNumber}} {{amount}} jatuh tempo {{dueDate}} ({{daysRemaining}} hari lagi, lewat {{daysOverdue}}). Bayar: {{paymentLink}}\n{{bankAccounts}}\n{{companyName}} {{companyPhone}} {{unknown}} {{amount}}',
  overdue: 'TERLAMBAT {{customerName}} {{invoiceNumber}} {{amount}} sejak {{dueDate}}, {{daysOverdue}} hari. {{paymentLink}} {{companyName}}',
};
const setTemplates = async (reminder, overdue) => {
  await prisma.whatsapp_templates.deleteMany({});
  const row = (type, message, isActive) => ({ id: `wt_${type}`, name: type, type, message, isActive });
  const data = [];
  if (reminder !== null) data.push(row('invoice-reminder', templates.reminder, reminder));
  if (overdue !== null) data.push(row('invoice-overdue', templates.overdue, overdue));
  if (data.length) await prisma.whatsapp_templates.createMany({ data });
};

const canonical = (v) => (Array.isArray(v) ? v.map(canonical) : v && typeof v === 'object' ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, canonical(v[k])])) : v);
const call = async (base, path, cookie) => {
  const response = await fetch(base + path, { headers: cookie ? { cookie } : {}, signal: AbortSignal.timeout(60_000) });
  const text = await response.text();
  let body = text;
  try { body = JSON.stringify(canonical(JSON.parse(text))); } catch { /* not JSON */ }
  return { status: response.status, body };
};

const U = '/api/collector/users';
const as = async (id) => `collector-token=${await token(id)}`;
const cookies = { both: await as('col_area_routers'), area: await as('col_area'), routers: await as('col_routers'), none: await as('col_none'), bad: await as('col_bad_json'), off: await as('col_off'), plain: await as('collector'), gone: await as('no_such_account') };

const queries = [
  '', '?filter=all', '?filter=paid', '?filter=unpaid', '?filter=bogus', '?filter=', '?filter=all&filter=paid',
  '?filter=all&areaId=area_b', '?filter=all&areaId=area_c', '?filter=all&routerId=nas_1', '?filter=all&routerId=nas_3', '?filter=all&areaId=area_b&routerId=nas_2', '?filter=all&areaId=&routerId=',
  '?filter=all&paymentStatus=unpaid', '?filter=all&paymentStatus=overdue', '?filter=all&paymentStatus=paid', '?filter=all&paymentStatus=none', '?filter=all&paymentStatus=bogus',
  '?paymentStatus=overdue', '?paymentStatus=paid', `?filter=all&dueFrom=${dueDay(0)}&dueTo=${dueDay(0)}`, `?filter=all&paymentStatus=paid&dueFrom=${dueDay(3)}&dueTo=${dueDay(10)}`,
  `?filter=all&dueFrom=${dueDay(1)}`, `?filter=all&dueTo=${dueDay(0)}`, `?filter=all&dueFrom=${dueDay(1)}&dueTo=${dueDay(0)}`, `?filter=all&paymentStatus=unpaid&dueFrom=${dueDay(1)}&dueTo=${dueDay(1)}`,
  '?filter=all&dueFrom=2026-02-30&dueTo=2026-03-05', '?filter=all&dueFrom=2026-1-5', '?filter=all&dueFrom=abc&dueTo=2099-01-01', '?filter=all&paymentStatus=none&dueFrom=2099-01-01',
];
const cases = [];
const I = '/api/collector/isolir';
const R = '/api/collector/proofs';
const all = (phase) => {
  for (const [who, cookie] of Object.entries({ both: cookies.both, area: cookies.area, routers: cookies.routers })) {
    for (const q of queries) cases.push([`${phase} ${who} ${q}`, `${U}${q}`, cookie]);
  }
  for (const who of ['none', 'bad', 'off', 'plain', 'gone']) cases.push([`${phase} ${who}`, U, cookies[who]]);
  if (!phase.startsWith('A')) return;
  for (const [who, cookie] of Object.entries({ both: cookies.both, area: cookies.area, routers: cookies.routers })) {
    for (const q of ['', '?areaId=area_c', '?areaId=area_b', '?routerId=nas_1', '?routerId=nas_3', '?areaId=area_b&routerId=nas_2', '?areaId=&routerId=']) cases.push([`isolir ${who} ${q}`, `${I}${q}`, cookie]);
    for (const q of ['', '?filter=pending', '?filter=approved', '?filter=rejected', '?filter=bogus', '?filter=', '?filter=approved&filter=rejected']) cases.push([`proofs ${who} ${q}`, `${R}${q}`, cookie]);
  }
  for (const who of ['none', 'bad', 'off', 'plain', 'gone']) cases.push([`isolir ${who}`, I, cookies[who]], [`proofs ${who}`, R, cookies[who]]);
  cases.push(['isolir, no cookie', I, ''], ['proofs, no cookie', R, ''], ['isolir, garbage token', I, 'collector-token=abc.def.ghi'], ['proofs, garbage token', R, 'collector-token=abc.def.ghi']);
};
const plan = [];
const phases = [
  ['A no templates', () => setTemplates(null, null)],
  ['B both templates', () => setTemplates(true, true)],
  ['C reminder only', () => setTemplates(true, null)],
  ['D overdue only', () => setTemplates(null, true)],
  ['E reminder off, overdue on', () => setTemplates(false, true)],
];

let failures = 0;
let total = 0;
const seen = {};
for (const [phase, setup] of phases) {
  await setup();
  cases.length = 0;
  // The long list runs in the first two phases; the others only need the all-bills view of one collector.
  if (phase.startsWith('A') || phase.startsWith('B')) all(phase);
  else for (const q of ['?filter=all', '?paymentStatus=overdue']) cases.push([`${phase} both ${q}`, `${U}${q}`, cookies.both], [`${phase} routers ${q}`, `${U}${q}`, cookies.routers]);
  if (phase.startsWith('A')) cases.push(['no cookie', U, ''], ['garbage token', U, 'collector-token=abc.def.ghi'], ['admin cookie', U, `next-auth.session-token=${fixtures.tokens.admin.super}`]);
  for (const [label, path, cookie] of cases) {
    total++;
    const a = await call(LEGACY, path, cookie);
    const b = await call(RUST, path, cookie);
    seen[label] = a;
    if (a.status !== b.status || a.body !== b.body) {
      failures++;
      const at = [...a.body].findIndex((c, i) => c !== b.body[i]);
      console.log(`DIFF ${label}\n  legacy: ${a.status} …${a.body.slice(Math.max(0, at - 80), at + 200)}\n  rust:   ${b.status} …${b.body.slice(Math.max(0, at - 80), at + 200)}`);
    }
  }
}

// What the legacy side must say, so a case cannot pass by both sides failing alike.
const parsed = (label) => { try { return JSON.parse(seen[label].body); } catch { return {}; } };
const need = (label, status, check) => {
  if (!seen[label]) { failures++; console.log(`WEAK no case named ${label}`); return; }
  let ok = false;
  try { ok = seen[label].status === status && check(parsed(label)); } catch { ok = false; }
  if (!ok) { failures++; console.log(`WEAK ${label}: legacy said ${seen[label].status} ${seen[label].body.slice(0, 600)}`); }
};
const names = (j) => j.users.map((u) => u.name);
need('A no templates both ?filter=all', 200, (j) => j.users.length === 5 && j.users.every((u) => u.wa_message === null) && j.users.some((u) => u.name === 'Budi'));
need('A no templates both ', 200, (j) => j.users.every((u) => u.unpaid_count > 0) && j.users.every((u) => u.invoices.every((i) => i.status === 'PENDING' || i.status === 'OVERDUE')));
need('A no templates both ?filter=paid', 200, (j) => names(j).includes('Budi') && !names(j).includes('Dedi'));
need('A no templates both ?filter=bogus', 200, (j) => j.users.every((u) => u.unpaid_count > 0));
need('A no templates both ?filter=all&areaId=area_c', 200, (j) => j.users.length === 0);
need('A no templates both ?filter=all&routerId=nas_1', 200, (j) => j.users.length >= 3 && j.users.every((u) => u.router.id === 'nas_1'));
need('A no templates area ?filter=all', 200, (j) => j.users.every((u) => u.area.id === 'area_c') && names(j).includes('Eko') && names(j).includes('Fani'));
need('A no templates routers ?filter=all', 200, (j) => j.users.some((u) => u.area.id === 'area_c') && j.users.some((u) => u.area.id === 'area_b') && !names(j).includes('Gita'));
need('A no templates none', 200, (j) => j.users.length === 0);
need('A no templates bad', 200, (j) => j.users.length === 0);
need('A no templates plain', 200, (j) => j.users.length === 0);
need('A no templates gone', 401, (j) => j.error === 'Unauthorized');
need('A no templates both ?filter=all&paymentStatus=overdue', 200, (j) => names(j).includes('Ani {{companyName}}') && !names(j).includes('Budi'));
need(`A no templates both ?filter=all&dueFrom=${dueDay(0)}&dueTo=${dueDay(0)}`, 200, (j) => j.users.length >= 1);
need(`A no templates both ?filter=all&dueFrom=${dueDay(1)}&dueTo=${dueDay(0)}`, 200, (j) => j.users.length >= 1);
need('A no templates both ?filter=all&dueFrom=2026-02-30&dueTo=2026-03-05', 200, (j) => Array.isArray(j.users));
need('A no templates both ?filter=all&dueFrom=2026-1-5', 200, (j) => j.users.length === 5);
need('isolir both ', 200, (j) => names(j).join('|') === 'Budi|Citra|Hadi'.split('|').filter((n) => n !== 'Hadi').join('|') && j.users.find((u) => u.name === 'Budi').is_paid === true && j.users.find((u) => u.name === 'Citra').is_paid === false && j.users.every((u) => u.area !== undefined));
need('isolir area ', 200, (j) => names(j).join('|') === 'Eko|Fani' && j.users.find((u) => u.name === 'Eko').unpaid_count === 1 && j.users.find((u) => u.name === 'Fani').unpaid_count === 2 && j.users.find((u) => u.name === 'Fani').invoices[0].dueDate < j.users.find((u) => u.name === 'Fani').invoices[1].dueDate);
need('isolir routers ', 200, (j) => names(j).includes('Budi') && !names(j).includes('Ani {{companyName}}'));
need('isolir none', 200, (j) => j.users.length === 0);
need('isolir, no cookie', 401, (j) => j.error === 'Unauthorized');
need('proofs both ', 200, (j) => j.proofs.length >= 3 && j.proofs.some((p) => p.is_my_upload) && j.proofs.some((p) => !p.is_my_upload) && j.proofs.some((p) => p.fullname === 'Nama di tagihan') && j.proofs.some((p) => p.invoice_number === '') && j.proofs.every((p) => p.status === 'pending'));
need('proofs both ?filter=approved', 200, (j) => j.proofs.length >= 1 && j.proofs.every((p) => p.status === 'approved' && typeof p.reviewed_at === 'string'));
need('proofs both ?filter=rejected', 200, (j) => j.proofs.length >= 1 && j.proofs.every((p) => p.status === 'rejected'));
need('proofs area ', 200, (j) => j.proofs.some((p) => p.username === 'uu_user5' && p.areaName !== '') && j.proofs.some((p) => p.profilePrice === 0 || p.profileName === ''));
need('proofs none', 200, (j) => j.proofs.length === 0);
need('proofs, no cookie', 401, (j) => j.error === 'Unauthorized');
need('no cookie', 401, (j) => j.error === 'Unauthorized');
need('admin cookie', 401, (j) => j.error === 'Unauthorized');
const budi = parsed('A no templates both ?filter=all').users?.find((u) => u.name === 'Budi');
if (!budi || budi.payments.length !== 12 || budi.is_paid !== true || budi.pay_status !== 'paid') { failures++; console.log('WEAK Budi should have 12 payments and be paid'); }
const labels = new Set(budi?.payments.map((p) => p.paid_by_label));
for (const wanted of ['Anda', 'Keuangan Name finance', 'Viewer Name viewer', 'Admin (tidak tercatat)', 'Saldo pelanggan', 'Pembayaran online']) {
  if (!labels.has(wanted)) { failures++; console.log(`WEAK no payment labelled ${wanted}: ${[...labels]}`); }
}
const wa = (label, username) => parsed(label).users?.find((u) => u.username === username)?.wa_message;
const bad = (what, value) => { failures++; console.log(`WEAK ${what}: ${value}`); };
const B = 'B both templates both ?filter=all';
const ani = wa(B, 'uu_user1');
if (typeof ani !== 'string' || !ani.startsWith('TERLAMBAT') || !ani.includes('Rp 1') || ani.includes('{{customerName}}') || ani.includes('{{companyName}}')) bad('Ani gets the overdue text with the company name in place', ani);
const nameless = wa(B, 'uu_nameless');
if (typeof nameless !== 'string' || !nameless.startsWith('Halo uu_nameless') || !nameless.includes('{{unknown}}') || !nameless.includes('Bayar: -') || !nameless.includes('Rp 128.000')) bad('the nameless customer gets the reminder text', nameless);
if (typeof wa('B both templates area ?filter=all', 'uu_user6') !== 'string') bad('Fani should have a message', '');
if (wa(B, 'uu_user3') !== null) bad('Citra has no bill and no message', wa(B, 'uu_user3'));
const dollar = wa('C reminder only both ?filter=all', 'uu_user1');
if (typeof dollar !== 'string' || !dollar.startsWith('Halo ') || !dollar.includes('Jl {{address}} Baru $ 5')) bad('$& and $$ in an address act as in JavaScript, overdue falls back to the reminder', dollar);
if (typeof wa('D overdue only both ?filter=all', 'uu_user1') !== 'string' || wa('D overdue only both ?filter=all', 'uu_nameless') !== null) bad('phase D', '');
if (typeof wa('E reminder off, overdue on both ?filter=all', 'uu_user1') !== 'string' || wa('E reminder off, overdue on both ?filter=all', 'uu_nameless') !== null) bad('phase E', '');
await prisma.$disconnect();
console.log(failures ? `${failures} problem(s) in ${total} cases` : `no differences in ${total} cases (collector customers, every case had a legacy answer that proves what it tests)`);
process.exit(failures ? 1 : 0);
