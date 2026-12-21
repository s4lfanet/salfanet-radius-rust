// GET /api/collector/setoran and /setoran/unassigned (the admin's view of collector settlements) on the legacy
// backend and on Rust, one database: payments on several company-local days (including the minute either side of
// midnight), every payment method, collectors active and not, confirmations by payment and by day, and the
// date/range rules.
//
//   COMPAT_FIXTURES=… DATABASE_URL=… node setoran-diff.mjs

import './guard.mjs';
import { readFileSync } from 'node:fs';
import { PrismaClient } from '@prisma/client';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const LEGACY = process.env.LEGACY_URL || 'http://127.0.0.1:3001';
const RUST = process.env.RUST_URL || 'http://127.0.0.1:3002';
const url = new URL(process.env.DATABASE_URL);
url.pathname = `/${fixtures.database}`;
const prisma = new PrismaClient({ datasourceUrl: url.href });

const DAY = 86_400_000;
const ago = (days) => new Date(Date.now() - days * DAY);
const jakartaDay = (date) => new Date(date.getTime() + 7 * 3_600_000).toISOString().slice(0, 10);
const D = (k) => jakartaDay(ago(k));
const at = (day, time) => new Date(`${day}T${time}+07:00`);

await prisma.pppoeUser.createMany({
  data: [
    { id: 'su_1', username: 'su_user1', password: 'x', name: 'Satu', phone: '62811', address: 'Jl. Satu', customerId: '30000001', areaId: 'area_b', profileId: 'plan_min', createdAt: ago(50), updatedAt: ago(50) },
    { id: 'su_2', username: 'su_user2', password: 'x', name: 'Dua', phone: '', address: '', createdAt: ago(50), updatedAt: ago(50) },
  ],
});
let seq = 0;
const pay = (collector, day, time, method, extra = {}) => ({
  id: `sp_${++seq}`, invoiceNumber: `SP-${seq}`, amount: 50000 + seq * 1000, status: 'PAID', dueDate: ago(30), createdAt: ago(40), updatedAt: ago(5),
  paidAt: at(day, time), paidById: collector, paymentMethod: method, customerName: `Pelanggan ${seq}`, customerUsername: `pl${seq}`,
  userId: seq % 3 === 0 ? 'su_1' : seq % 3 === 1 ? 'su_2' : null, customerPhone: seq % 2 ? '62899' : null, ...extra,
});
const d1 = D(3), d2 = D(2), d3 = D(1), d4 = D(5);
const invoices = [
  // collector: day d1 (all confirmed), d2 (some), d3 (none), the edges of d2
  pay('collector', d1, '08:00:00', 'cash'), pay('collector', d1, '09:30:10', 'transfer', { collectorProof: 'data:image/png;base64,AAAA' }), pay('collector', d1, '23:59:59.999', null),
  pay('collector', d2, '00:00:00.000', 'cash'), pay('collector', d2, '10:00:00', 'cash', { settlementConfirmedById: 'finance', settlementConfirmedAt: ago(1.5) }),
  pay('collector', d2, '11:00:00', 'qris', { collectorProof: '' }), pay('collector', d3, '07:00:00', 'cash'), pay('collector', d3, '12:00:00', 'discount'),
  pay('collector', d4, '13:00:00', 'cash', { settlementConfirmedById: 'gone_admin', settlementConfirmedAt: ago(4) }),
  // others: an inactive collector with payments, a collector with a day record, a payer who is not a collector
  pay('ex_collector', d1, '14:00:00', 'cash'), pay('col_area', d1, '15:00:00', 'cash'), pay('col_area', d1, '16:00:00', 'transfer'),
  pay('col_off', d2, '17:00:00', 'cash'), pay('finance', d2, '18:00:00', 'cash'),
  // cancelled/pending are never settlements; one with no paidAt cannot match
  { ...pay('collector', d1, '08:30:00', 'cash'), status: 'PENDING' },
  // Unassigned: nobody took the money (kept / left out)
  pay(null, d1, '08:10:00', 'cash'), pay(null, d1, '08:20:00', 'transfer'), pay(null, d1, '08:25:00', null), pay(null, d1, '08:30:30', 'qris'), pay(null, d1, '08:40:00', 'discount'),
  pay(null, d1, '08:50:00', 'cash', { invoiceType: 'TOPUP' }), pay(null, d2, '09:00:00', 'cash'), pay(null, d2, '23:59:59.999', 'cash'), pay(null, D(0), '00:00:00.000', 'cash'),
  pay(null, d3, '10:00:00', 'transfer', { id: 'sp_manual' }),
];
await prisma.invoice.createMany({ data: invoices });
await prisma.manualPayment.create({ data: { id: 'sm_1', invoiceId: 'sp_manual', userId: 'su_1', amount: 1, paymentDate: ago(1), bankName: 'x', accountName: 'y', status: 'APPROVED', createdAt: ago(1), updatedAt: ago(1) } });
// More than the 500-row cap of the unassigned list, on one day of their own.
const flood = D(20);
await prisma.invoice.createMany({ data: Array.from({ length: 505 }, (_, i) => ({ ...pay(null, flood, '06:00:00', 'cash', { id: `sf_${i}`, invoiceNumber: `SF-${i}`, amount: 1000, paidAt: new Date(at(flood, '06:00:00').getTime() + i * 1000) })})) });
await prisma.collectorSettlementConfirmation.createMany({
  data: [
    { id: 'sc_1', collectorId: 'collector', date: d1, confirmedBy: 'super', confirmedAt: ago(2.9) },
    { id: 'sc_2', collectorId: 'collector', date: d2, confirmedBy: 'finance', confirmedAt: ago(1.2) },
    { id: 'sc_3', collectorId: 'col_area', date: d1, confirmedBy: 'admin_gone', confirmedAt: ago(2.8) },
  ],
});

const canonical = (v) => (Array.isArray(v) ? v.map(canonical) : v && typeof v === 'object' ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, canonical(v[k])])) : v);
const call = async (base, path, cookie) => {
  const response = await fetch(base + path, { headers: cookie ? { cookie } : {}, signal: AbortSignal.timeout(60_000) });
  const text = await response.text();
  let body = text;
  try { body = JSON.stringify(canonical(JSON.parse(text))); } catch { /* not JSON */ }
  return { status: response.status, body };
};

const S = '/api/collector/setoran';
const U = '/api/collector/setoran/unassigned';
const admin = (who) => `next-auth.session-token=${fixtures.tokens.admin[who]}`;
const sq = [
  '', `?date=${d1}`, `?date=${d2}`, `?date=${d3}`, `?date=${d4}`, '?date=', '?date=bad', '?date=2026-1-5', '?date=2026-02-30', '?date=2026-13-01', `?date=${D(400)}`,
  `?from=${d1}&to=${d1}`, `?from=${d1}&to=${d3}`, `?from=${d4}&to=${d3}`, `?from=${d3}&to=${d1}`, `?from=${d1}`, `?to=${d3}`, `?from=&to=${d3}`, `?from=${d1}&to=`,
  `?from=2026-01-01&to=2026-04-03`, `?from=2026-01-01&to=2026-04-04`, '?from=2026-02-30&to=2026-03-05', '?from=2026-1-5&to=2026-01-06', '?from=2026-13-01&to=2026-13-02', `?date=bad&from=${d1}&to=${d2}`, `?date=${d1}&from=${d2}&to=${d3}`,
];
const uq = ['', `?date=${d1}`, `?date=${d2}`, `?date=${d3}`, `?date=${flood}`, `?from=${d1}&to=${d3}`, `?from=${d3}&to=${d1}`, `?to=${d1}`, `?from=${d2}`, '?date=bad', '?from=&to=', '?from=2026-02-30&to=2026-03-05', '?date=2026-13-01', `?from=${flood}&to=${D(0)}`];
const cases = [];
for (const who of ['super', 'finance', 'viewer']) {
  for (const q of sq) cases.push([`setoran ${who} ${q}`, `${S}${q}`, admin(who)]);
  for (const q of uq) cases.push([`unassigned ${who} ${q}`, `${U}${q}`, admin(who)]);
}
for (const who of ['disabled', 'ghost']) cases.push([`setoran ${who}`, S, admin(who)], [`unassigned ${who}`, U, admin(who)]);
cases.push(['setoran no cookie', S, ''], ['unassigned no cookie', U, ''], ['setoran garbage', S, 'next-auth.session-token=abc'], ['unassigned garbage', U, 'next-auth.session-token=abc']);

let failures = 0;
const seen = {};
for (const [label, path, cookie] of cases) {
  const a = await call(LEGACY, path, cookie);
  const b = await call(RUST, path, cookie);
  seen[label] = a;
  if (a.status !== b.status || a.body !== b.body) {
    failures++;
    const i = [...a.body].findIndex((c, k) => c !== b.body[k]);
    console.log(`DIFF ${label}\n  legacy: ${a.status} …${a.body.slice(Math.max(0, i - 80), i + 200)}\n  rust:   ${b.status} …${b.body.slice(Math.max(0, i - 80), i + 200)}`);
  }
}
const parsed = (label) => { try { return JSON.parse(seen[label].body); } catch { return {}; } };
const need = (label, status, check) => {
  if (!seen[label]) { failures++; console.log(`WEAK no case named ${label}`); return; }
  let ok = false;
  try { ok = seen[label].status === status && check(parsed(label)); } catch { ok = false; }
  if (!ok) { failures++; const j = parsed(label);
    const brief = Array.isArray(j) ? JSON.stringify(j.filter((c) => c.invoice_count > 0).map((c) => [c.collector_id, c.invoice_count, c.confirmed_by, c.cash_amount, c.transfer_amount, c.invoices.map((i) => [i.has_proof, i.phone, i.confirmed_by])])) : seen[label].body.slice(0, 300);
    console.log(`WEAK ${label}: legacy said ${seen[label].status} ${brief}`); }
};
const mine = (j, id = 'collector') => j.find((c) => c.collector_id === id);
need(`setoran super ?date=${d1}`, 200, (j) => mine(j).invoice_count === 2 && mine(j).confirmed_by !== null && !j.some((c) => c.invoices.some((i) => i.paymentMethod === null)));
need(`setoran super ?date=${d1}`, 200, (j) => mine(j).invoices.some((i) => i.has_proof) && mine(j, 'col_area').transfer_amount > 0 && mine(j, 'col_area').confirmed_by === 'Admin' && mine(j).invoices.some((i) => i.phone === '62899' || i.phone === '62811'));
need(`setoran super ?date=${d2}`, 200, (j) => mine(j).invoice_count === 3 && mine(j).confirmed_by !== null && mine(j).invoices.every((i) => i.confirmed_by !== null) && mine(j, 'col_off').invoice_count === 1 && mine(j, 'col_off').confirmed_by === null);
need(`setoran super ?date=${d3}`, 200, (j) => mine(j).invoice_count === 1 && mine(j).confirmed_by === null);
need(`setoran super ?from=${d1}&to=${d3}`, 200, (j) => mine(j).days.length === 3 && mine(j).days[0].date > mine(j).days[2].date && mine(j).confirmed_by === null);
need(`setoran super ?from=${d3}&to=${d1}`, 400, (j) => j.error === 'Rentang tanggal tidak valid');
need('setoran super ?date=bad', 400, (j) => j.error === 'Format tanggal harus YYYY-MM-DD');
need('setoran super ?from=2026-01-01&to=2026-04-04', 400, (j) => /93/.test(j.error));
need('setoran viewer ', 403, (j) => j.success === false);
need('setoran ghost', 401, () => true);
need('setoran no cookie', 401, () => true);
need(`unassigned super ?date=${d1}`, 200, (j) => j.count === 3 && j.invoices.every((i) => ['cash', 'transfer', null].includes(i.paymentMethod)) && j.total_amount > 0);
need(`unassigned super ?date=${d3}`, 200, (j) => j.count === 0);
need(`unassigned super ?date=${flood}`, 200, (j) => j.count === 500 && j.invoices.length === 500);
need(`unassigned super ?from=${d3}&to=${d1}`, 400, (j) => j.error === 'Rentang tanggal tidak valid');
need('unassigned super ?date=bad', 400, (j) => j.error === 'Rentang tanggal tidak valid');
need('unassigned no cookie', 401, () => true);
await prisma.$disconnect();
console.log(failures ? `${failures} problem(s) in ${cases.length} cases` : `no differences in ${cases.length} cases (collector settlements for admins, every case had a legacy answer that proves what it tests)`);
process.exit(failures ? 1 : 0);
