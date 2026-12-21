// POST (mark as read) and DELETE /api/collector/notifications on both backends, each on its own copy of the database.
// Compared: the responses and the notification rows left behind.
import { compareTables, finish, scenario, seed } from './write-diff.mjs';
import { readFileSync } from 'node:fs';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const mine = `collector-token=${fixtures.tokens.collector}`;
const PATH = '/api/collector/notifications';
const at = (k) => new Date(Date.now() - k * 3_600_000).toISOString().replace('T', ' ').slice(0, 23);

// Start from an empty bell so the counts below are exact.
await seed(`DELETE FROM collector_notifications`);
const row = (id, owner, read) => seed(`INSERT INTO collector_notifications (id, collectorId, type, title, message, readAt, createdAt)
  VALUES ('${id}', '${owner}', 'payment', 'Judul ${id}', 'Pesan ${id}', ${read ? `'${at(1)}'` : 'NULL'}, '${at(2)}')`);
for (let i = 1; i <= 6; i++) await row(`wn_${i}`, 'collector', false);
await row('wn_read', 'collector', true);
await row('wn_other', 'ex_collector', false);
await row('wn_other_read', 'ex_collector', true);
// More than 100 ids in one request: only the first 100 strings count.
await row('wn_late', 'collector', false);

const post = (body, note, expect, cookie = mine) => ({ method: 'POST', path: PATH, cookie, body, note, expect });
const del = (query, note, expect, cookie = mine) => ({ method: 'DELETE', path: PATH + query, cookie, note, expect });
const denied = { status: 401, error: 'Unauthorized' };
const noTarget = { status: 400, error: 'ids atau all wajib diisi' };
const noQuery = { status: 400, error: 'id atau read=true wajib diisi' };
const updated = (n) => ({ status: 200, updated: n });
const deleted = (n) => ({ status: 200, deleted: n });
const many = Array.from({ length: 100 }, (_, i) => `x${i}`);

await scenario('notifications POST', [
  post({ all: true }, 'tanpa cookie', denied, ''),
  post({ all: true }, 'token rusak', denied, 'collector-token=abc.def.ghi'),
  post({ all: true }, 'kolektor yang kini finance', denied, `collector-token=${fixtures.tokens.collectorRoleChanged}`),
  post({ all: true }, 'cookie admin', denied, `next-auth.session-token=${fixtures.tokens.admin.super}`),
  post({}, 'kosong', noTarget),
  post('{', 'JSON rusak', noTarget),
  post('null', 'null', noTarget),
  post('[1]', 'larik', noTarget),
  post({ ids: [] }, 'ids kosong', noTarget),
  post({ ids: 'wn_1' }, 'ids bukan larik', noTarget),
  post({ ids: [1, null] }, 'ids tanpa teks', noTarget),
  post({ all: false }, 'all false', noTarget),
  post({ ids: ['wn_other'] }, 'milik orang lain', updated(0)),
  post({ ids: ['wn_read'] }, 'sudah dibaca', updated(0)),
  post({ ids: [...many, 'wn_late'] }, 'id ke-101 diabaikan', updated(0)),
  post({ ids: [1, ...many.slice(1), 'wn_late'] }, 'bukan teks disaring sebelum dipotong', updated(1)),
  post({ ids: ['wn_1', 'wn_2', 'wn_2', 'tidak-ada', 7] }, 'dua ditandai', updated(2)),
  post({ ids: ['wn_1'], all: 0 }, 'all 0 dengan ids yang sudah dibaca', updated(0)),
]);
await compareTables(['collector_notifications']);

await scenario('notifications DELETE', [
  del('?read=true', 'tanpa cookie', denied, ''),
  del('', 'tanpa parameter', noQuery),
  del('?id=', 'id kosong', noQuery),
  del('?read=1', 'read bukan persis "true"', noQuery),
  del('?id=wn_other', 'milik orang lain', deleted(0)),
  del('?id=wn_3', 'satu, belum dibaca', deleted(1)),
  del('?id=wn_3', 'sudah tidak ada', deleted(0)),
  del('?read=true&id=wn_4', 'id didahulukan', deleted(1)),
  del('?id=wn_5&id=wn_6', 'id ganda: yang pertama', deleted(1)),
  del('?read=true', 'semua yang dibaca (wn_1, wn_2, wn_late, wn_read)', deleted(4)),
  del('?read=true', 'kedua kali', deleted(0)),
]);
await compareTables(['collector_notifications']);

// Only wn_6 is unread and the other collector's row stays.
await scenario('notifications POST all', [
  post({ all: 'ya' }, 'all teks: truthy', updated(1)),
  post({ all: true }, 'tidak ada sisa', updated(0)),
]);
await compareTables(['collector_notifications']);
await finish();
