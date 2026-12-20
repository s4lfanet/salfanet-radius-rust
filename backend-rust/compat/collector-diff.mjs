// A collector's own collection history on the legacy backend and on Rust: /api/collector/my-collections, /history and
// /my-settlements with months and days of every kind, as the collector, as admins, as someone whose role changed, with a
// broken cookie and with none. One database, both backends.
//
//   COMPAT_FIXTURES=… DATABASE_URL=… node collector-diff.mjs
//
// (The seed already holds two older collections of this collector, so 24 months count 13.) The invoices are dated relative to now (none within three days of a month boundary of the windows asked for), so the run
// does not depend on the day it happens on.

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
const ago = (days, extraMs = 0) => new Date(Date.now() - days * DAY - extraMs);
const rows = [
  // [days ago, method, customer, amount]
  [10, 'cash', 'cust_1', 150000], [10.5, null, 'cust_2', 99000], [12, 'transfer', 'cust_1', 120000], [15, 'discount', 'cust_3', 5000],
  [20, 'qris', null, 70000], [45, 'cash', 'cust_2', 111000], [75, 'transfer', 'cust_3', 80000], [120, 'cash', 'cust_1', 90000],
  [150, 'cash', 'cust_gone', 60000], [250, 'cash', 'cust_1', 33000], [400, 'cash', 'cust_2', 44000], [900, 'cash', 'cust_1', 55000],
];
for (const [n, [days, paymentMethod, userId, amount]] of rows.entries()) {
  await prisma.invoice.create({
    data: {
      id: `mc_${n}`, invoiceNumber: `MC-${n}`, amount, status: 'PAID', paidAt: ago(days, n * 7919), paidById: 'collector', paymentMethod,
      userId: userId === 'cust_gone' ? null : userId, customerName: `Pelanggan ${n}`, customerUsername: `user_${n}`, dueDate: ago(days + 5),
      createdAt: ago(days + 6), updatedAt: ago(days),
    },
  });
}
// Not this collector's: paid by someone else, paid by nobody, and still open.
await prisma.invoice.create({ data: { id: 'mc_other', invoiceNumber: 'MC-OTHER', amount: 1, status: 'PAID', paidAt: ago(5), paidById: 'ex_collector', dueDate: ago(9), userId: 'cust_1' } });
await prisma.invoice.create({ data: { id: 'mc_none', invoiceNumber: 'MC-NONE', amount: 2, status: 'PAID', paidAt: ago(6), dueDate: ago(9), userId: 'cust_1' } });
await prisma.invoice.create({ data: { id: 'mc_open', invoiceNumber: 'MC-OPEN', amount: 3, status: 'PENDING', paidById: 'collector', dueDate: ago(-9), userId: 'cust_1' } });

// A day's settlement: two transfers with proofs, one proof image, and a confirmation by a known admin and by one that is gone.
const jakartaDay = (date) => new Date(date.getTime() + 7 * 3_600_000).toISOString().slice(0, 10);
const day0 = jakartaDay((await prisma.invoice.findUniqueOrThrow({ where: { id: 'mc_0' } })).paidAt);
const day2 = jakartaDay((await prisma.invoice.findUniqueOrThrow({ where: { id: 'mc_2' } })).paidAt);
await prisma.invoice.update({ where: { id: 'mc_0' }, data: { collectorProof: 'data:image/png;base64,AAAA' } });
await prisma.invoice.update({ where: { id: 'mc_1' }, data: { collectorProof: '' } });
await prisma.paymentProof.createMany({
  data: [
    { id: 'mcp_1', invoiceId: 'mc_2', username: 'user_2', amount: 120000, status: 'pending', createdAt: ago(12) },
    { id: 'mcp_2', invoiceId: 'mc_2', username: 'user_2', amount: 120000, status: 'rejected', rejectReason: 'buram', createdAt: ago(11.9) },
  ],
});
await prisma.collectorSettlementConfirmation.createMany({
  data: [
    { id: 'mcs_1', collectorId: 'collector', date: day0, confirmedBy: 'super', confirmedAt: ago(1) },
    { id: 'mcs_2', collectorId: 'collector', date: day2, confirmedBy: 'admin_gone', confirmedAt: ago(2) },
    { id: 'mcs_3', collectorId: 'ex_collector', date: day0, confirmedBy: 'super', confirmedAt: ago(1) },
  ],
});

// The bell: 32 recent rows (every other one unread, odd ones without a link), one unread row older than the 30-day
// window (counted, not listed), one read row old enough to be tidied away, and someone else's row.
await prisma.collectorNotification.createMany({
  data: [
    ...Array.from({ length: 32 }, (_, i) => ({
      id: `mn_${i}`, collectorId: 'collector', type: i % 3 === 0 ? 'payment' : 'ticket', title: `Judul ${i}`, message: `Pesan ${i}`,
      link: i % 2 ? null : `/collector/${i}`, readAt: i % 2 ? ago(0.005) : null, createdAt: ago(0.01 * (i + 1)),
    })),
    { id: 'mn_old_unread', collectorId: 'collector', type: 'payment', title: 'Lama', message: 'Belum dibaca', createdAt: ago(40) },
    { id: 'mn_ancient_read', collectorId: 'collector', type: 'payment', title: 'Kuno', message: 'Sudah dibaca', readAt: ago(60), createdAt: ago(70) },
    { id: 'mn_other', collectorId: 'ex_collector', type: 'payment', title: 'Orang lain', message: 'Bukan milik', createdAt: ago(0.02) },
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

const P = '/api/collector/my-collections';
const H = '/api/collector/history';
const S = '/api/collector/my-settlements';
const N = '/api/collector/notifications';
const good = `collector-token=${fixtures.tokens.collector}`;
const cases = [
  ['default', P, good], ['months=1', `${P}?months=1`, good], ['months=2', `${P}?months=2`, good], ['months=3', `${P}?months=3`, good],
  ['months=6', `${P}?months=6`, good], ['months=12', `${P}?months=12`, good], ['months=24', `${P}?months=24`, good],
  ['months=999 is capped', `${P}?months=999`, good], ['months=0', `${P}?months=0`, good], ['months=-1', `${P}?months=-1`, good],
  ['months=abc', `${P}?months=abc`, good], ['months empty', `${P}?months=`, good], ['months=2.9', `${P}?months=2.9`, good],
  ['months=3x', `${P}?months=3x`, good], ['months= 3', `${P}?months=%203`, good], ['months=0x2', `${P}?months=0x2`, good],
  ['months=+4', `${P}?months=%2B4`, good], ['months twice', `${P}?months=1&months=24`, good],
  ['role changed', P, `collector-token=${fixtures.tokens.collectorRoleChanged}`],
  ['technician token', P, `collector-token=${fixtures.tokens.technician}`],
  ['garbage token', P, 'collector-token=abc.def.ghi'], ['no cookie', P, ''],

  // /history: the collector's own, then the admin's view of all of them
  ...['', '?months=1', '?months=3', '?months=24', '?months=999', '?months=0', '?months=abc', '?months=2x', '?months=1&months=24'].map((q) => [`history as collector ${q}`, `${H}${q}`, good]),
  ...['super', 'finance', 'viewer', 'disabled', 'ghost'].flatMap((who) => ['', '?months=1', '?months=24', '?months=abc'].map((q) => [`history as ${who} ${q}`, `${H}${q}`, `next-auth.session-token=${fixtures.tokens.admin[who]}`])),
  ['history, collector who is now finance', H, `collector-token=${fixtures.tokens.collectorRoleChanged}`],
  ['history, garbage token', H, 'collector-token=abc.def.ghi'], ['history, no cookie', H, ''],

  // /my-settlements
  ...[`?date=${day0}`, `?date=${day2}`, '', '?date=', '?date=2020-01-01', '?date=abc', '?date=2026-13-01', '?date=2026-02-30', '?date=2026-04-31', '?date=2026-1-5', `?date=${day0}&date=${day2}`].map((q) => [`settlements ${q}`, `${S}${q}`, good]),
  ['settlements, collector who is now finance', `${S}?date=${day0}`, `collector-token=${fixtures.tokens.collectorRoleChanged}`],
  ['settlements, garbage token', S, 'collector-token=abc.def.ghi'], ['settlements, no cookie', S, ''],

  // /notifications (reading only)
  ['notifications', N, good],
  ['notifications, collector who is now finance', N, `collector-token=${fixtures.tokens.collectorRoleChanged}`],
  ['notifications, garbage token', N, 'collector-token=abc.def.ghi'], ['notifications, no cookie', N, ''],
];
let failures = 0;
const seen = {};
for (const [label, path, cookie] of cases) {
  const a = await call(LEGACY, path, cookie);
  const b = await call(RUST, path, cookie);
  seen[label] = a;
  if (a.status !== b.status || a.body !== b.body) {
    failures++;
    const at = [...a.body].findIndex((c, i) => c !== b.body[i]);
    console.log(`DIFF ${label}\n  legacy: ${a.status} …${a.body.slice(Math.max(0, at - 80), at + 160)}\n  rust:   ${b.status} …${b.body.slice(Math.max(0, at - 80), at + 160)}`);
  }
}
// What the legacy side must say, so a case cannot pass by both sides failing alike.
const parsed = (label) => { try { return JSON.parse(seen[label].body); } catch { return {}; } };
const need = (label, status, check) => {
  if (!seen[label]) { failures++; console.log(`WEAK no case named ${label}`); return; }
  if (seen[label].status !== status || !check(parsed(label))) { failures++; console.log(`WEAK ${label}: legacy said ${seen[label].status} total_count=${parsed(label).total_count} ${seen[label].body.slice(-400)}`); }
};
need('default', 200, (j) => j.total_count === 9 && j.recent.length === 9 && j.monthly.length >= 3);
need('months=1', 200, (j) => j.total_count === 5 && j.recent.some((r) => r.customerId === '' || r.customerId));
need('months=24', 200, (j) => j.total_count === 13 && j.monthly[0].month > j.monthly.at(-1).month);
need('months=999 is capped', 200, (j) => j.total_count === 13);
need('months=0', 200, (j) => j.total_count === 0);
need('months=-1', 200, (j) => j.total_count === 0);
need('months=abc', 500, () => true);
need('months empty', 200, (j) => j.total_count === 9);
need('months=3x', 200, (j) => j.total_count === 7);
need('months=0x2', 200, (j) => j.total_count === 6);
need('role changed', 401, () => true);
need('no cookie', 401, () => true);
need('history as collector ', 200, (j) => j.total_count === 7 && j.collector_id === 'collector' && typeof j.collector_name === 'string');
need('history as collector ?months=1', 200, (j) => j.total_count === 3);
need('history as collector ?months=abc', 500, () => true);
need('history as super ', 200, (j) => Array.isArray(j) && j.length >= 1 && j.every((c) => Array.isArray(c.monthly)));
need('history as finance ?months=abc', 500, () => true);
need('history as viewer ', 403, (j) => j.error === 'Forbidden');
need('history as ghost ', 401, (j) => j.error === 'Unauthorized');
need('history, no cookie', 401, (j) => j.error === 'Unauthorized');
need(`settlements ?date=${day0}`, 200, (j) => j.date === day0 && j.summary.invoice_count >= 1 && j.invoices.some((i) => i.has_proof === true) && j.confirmation?.confirmed_by !== 'Admin' && typeof j.confirmation?.confirmed_at === 'string');
need(`settlements ?date=${day2}`, 200, (j) => j.invoices.some((i) => i.proof_status === 'rejected' && i.proof_reject_reason === 'buram') && j.confirmation?.confirmed_by === 'Admin');
need('settlements ?date=2020-01-01', 200, (j) => j.invoices.length === 0 && j.confirmation === null);
need('settlements ?date=abc', 500, () => true);
need('settlements, no cookie', 401, (j) => j.error === 'Unauthorized');
need('notifications', 200, (j) => j.success === true && j.events.length === 30 && j.unread === 17 && j.events[0].read === false && j.events[0].link === '/collector/0' && j.events[1].link === null && j.events[1].read === true && !j.events.some((e) => e.id === 'mn_other'));
need('notifications, no cookie', 401, (j) => j.error === 'Unauthorized');
const counted = parsed('months=24').monthly.reduce((n, m) => n + m.cash_amount + m.transfer_amount, 0);
if (!(counted > 0)) { failures++; console.log('WEAK the cash and transfer totals are empty'); }
await prisma.$disconnect();
console.log(failures ? `${failures} problem(s) in ${cases.length} cases` : `no differences in ${cases.length} cases (collector history, every case had a legacy answer that proves what it tests)`);
process.exit(failures ? 1 : 0);
