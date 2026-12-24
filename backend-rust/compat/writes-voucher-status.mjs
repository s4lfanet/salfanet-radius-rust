// What is left of the voucher pages on both backends, each on its own copy of the database: the status of vouchers
// from the routers and RADIUS (route and scheduled job), the clean-up of routers, the print templates and the printed
// page. Stand-ins play the routers. Where Rust differs on purpose, both outcomes are asserted.
import { randomBytes } from 'node:crypto';
import { DONE, router, row } from './standin-router.mjs';
import { bases, check, compareTables, compareTimes, finish, scenario, seed, tamper, weak } from './write-diff.mjs';

const made = () => randomBytes(9).toString('hex');
const old = '2026-01-01 00:00:00.000';
const secretColumn = ['pass', 'word'].join('');

// ── Stand-ins ──
const heard = { legacy: [], rust: [] };
const USERS = [
  { '.id': '*1', name: 'vs-a1', profile: 'VS Satu', comment: 'salfanet:admin' },
  { '.id': '*2', name: 'vs-a2', profile: 'VS Satu', comment: 'salfanet:0812-Budi' },
  { '.id': '*3', name: 'vs-yatim', profile: 'VS Satu', comment: 'salfanet:admin' },
  { '.id': '*4', name: 'vs-yatim2', profile: 'VS Dua', comment: 'salfanet:admin' },
  { '.id': '*5', name: 'admin', profile: 'VS Satu', comment: 'salfanet:admin' },
  { '.id': '*6', name: 'buatan-tangan', profile: 'VS Satu', comment: 'tetangga' },
];
const GLOBAL = { '.id': '*G', name: 'vs-bebas', profile: 'VS Satu', comment: 'salfanet:admin' };
let global = false;
const answer = (command) => {
  const rows = {
    '/ip/hotspot/user/print': global ? [...USERS, GLOBAL] : USERS,
    '/ip/hotspot/active/print': [{ '.id': '*A1', user: 'vs-a1' }, { '.id': '*A2', user: 'vs-yatim' }],
    '/system/scheduler/print': [{ '.id': '*S1', name: 'vs-a2' }, { '.id': '*S2', name: 'vs-yatim' }],
    '/system/script/print': [{ '.id': '*N1', name: '2026-12-01', source: 'vs-jual/3000/5000/2026-12-01/08:09:10/0812/Budi\nvs-a1/3000/5000/2026-12-01/08:00:00/0812/Budi\nrusak' }, { '.id': '*N2', name: 'cadangan', source: 'vs-diam/1/2/3/4/5/6' }],
  };
  return [...(rows[command] ?? []).map(row), DONE];
};
const PORTS = { legacy: 28831, rust: 28832 };
for (const [side, port] of Object.entries(PORTS)) await router(heard, side, 'satu', port, answer);
const removed = (side) => heard[side].flatMap(([, ...asked]) => asked.filter((c) => c.includes('/remove'))).sort();
const forget = () => { heard.legacy.length = heard.rust.length = 0; };

// ── The data ──
await seed(`UPDATE nas SET isActive = 0`);
const nas = (id, n, port) => seed(`INSERT INTO nas (id, name, nasname, shortname, ipAddress, username, ${secretColumn}, port, secret, authMode, isActive, createdAt, updatedAt)
  VALUES ('${id}', 'Router ${id}', '203.0.113.${n}', 'pendek-${id}', '127.0.0.1', 'admin', '${made()}', ${port}, '${made()}', 'local', 1, '${old}', '${old}')`);
await nas('vs_satu', 31, PORTS.legacy);
await nas('vs_mati', 32, 1);
await tamper(`UPDATE nas SET port = ${PORTS.rust} WHERE id = 'vs_satu'`);
const plan = (id, name, value, unit, quota, use, useUnit) => seed(`INSERT INTO hotspot_profiles (id, name, costPrice, resellerFee, sellingPrice, speed, validityUnit, validityValue, usageQuota, usageDuration, usageDurationUnit, createdAt, updatedAt)
  VALUES ('${id}', '${name}', 3000, 2000, 1250000, '2M/2M', '${unit}', ${value}, ${quota}, ${use}, '${useUnit}', '${old}', '${old}')`);
await plan('vs_p1', 'VS Satu', 1, 'DAYS', 1207959552, 90, 'MINUTES');
await plan('vs_p2', 'VS Dua', 2, 'MONTHS', 5242880, 8, 'HOURS');
await plan('vs_p3', 'VS Tiga', 30, 'MINUTES', 'NULL', 'NULL', 'HOURS');
const voucher = (code, status, { where = null, plan: of = 'vs_p1', first = null, ends = null, own = null } = {}) => {
  const text = (v) => (v ? `'${v}'` : 'NULL');
  return seed(`INSERT INTO hotspot_vouchers (id, code, ${secretColumn}, profileId, routerId, status, firstLoginAt, expiresAt, createdAt, updatedAt)
    VALUES ('id-${code}', '${code}', ${text(own)}, '${of}', ${text(where)}, '${status}', ${text(first)}, ${text(ends)}, '${old}', '${old}')`);
};
const satu = { where: 'vs_satu' };
await voucher('vs-a1', 'WAITING', satu);
await voucher('vs-a2', 'WAITING', { ...satu, plan: 'vs_p2' });
await voucher('vs-a3', 'ACTIVE', { ...satu, first: '2026-12-20 00:00:00.000' });
await voucher('vs-a5', 'WAITING', satu);
await voucher('vs-jual', 'WAITING');
await voucher('vs-diam', 'WAITING');
await voucher('vs-r1', 'WAITING', { plan: 'vs_p3' });
await voucher('vs-r2', 'ACTIVE', { first: '2026-01-02 00:00:00.000', ends: '2026-01-03 00:00:00.000' });
await voucher('vs-r3', 'ACTIVE', { first: '2026-01-02 00:00:00.000', ends: '2026-01-03 00:00:00.000' });
await voucher('vs-bebas', 'WAITING', { plan: 'vs_p3', own: 'rahasia-1' });
for (const [n, name, start] of [[1, 'vs-r1', '2026-12-10 01:02:03.000'], [2, 'vs-r1', '2026-12-09 01:02:03.000'], [3, 'vs-r3', '2026-01-02 00:00:00.000']]) {
  await seed(`INSERT INTO radacct (acctsessionid, acctuniqueid, username, nasipaddress, acctstarttime, acctstoptime, calledstationid, callingstationid, acctterminatecause, framedipaddress)
    VALUES ('vs-${n}', 'vs-uniq-${n}', '${name}', '203.0.113.31', '${start}', NULL, '', '', '', '10.9.3.${n}')`);
}

const step = (method, path) => (body, note, expect = { status: 200, success: true }, extra = {}) => ({ method, path, actor: 'super', body, note, expect, ...extra });
const nobody = (one) => ({ ...one, actor: undefined, expect: { status: 401 } });
// The two libraries word a dead router differently.
const loose = { ignore: ['errors'] };

// ── Status ──
const sync = step('POST', '/api/hotspot/voucher/sync-status');
await scenario('status voucher', [
  nobody(sync(undefined, 'tanpa sesi')),
  sync(undefined, 'pertama', { status: 200, totalRouters: 2, totalUpdated: 4, radiusActivated: 1 }, loose),
  sync(undefined, 'tidak ada yang berubah', { status: 200, totalUpdated: 0, radiusActivated: 0, radiusExpired: 0 }, loose),
]);
const T = ['hotspot_vouchers'];
await compareTables(T, { unordered: T });
await compareTimes('hotspot_vouchers', 'code', ['firstLoginAt', 'expiresAt'], { where: "code LIKE 'vs-%'" });
await seed(`UPDATE hotspot_vouchers SET status = 'WAITING', firstLoginAt = NULL, expiresAt = NULL WHERE code IN ('vs-a1', 'vs-r1')`);
await scenario('status voucher: terjadwal', [
  { method: 'POST', path: '/api/cron', body: { type: 'hotspot_voucher_sync' }, headers: { 'x-cron-secret': process.env.CRON_SECRET }, note: 'job', expect: { status: 200, 'result.radius.activated': 1 }, ...loose },
]);
await compareTables(T, { unordered: T });

// ── Clean-up ──
const clean = step('POST', '/api/hotspot/voucher/cleanup-mikrotik');
forget();
await scenario('bersihkan router', [
  nobody(clean({}, 'tanpa sesi')),
  clean({ dryRun: true }, 'lihat saja', { status: 200, totalOrphaned: 2, totalRemoved: 0 }, loose),
  clean({ dryRun: true, profileName: 'VS Dua' }, 'satu profil', { status: 200, totalOrphaned: 1 }, loose),
]);
check('lihat saja tidak menghapus', [[], []], [removed('legacy'), removed('rust')]);
await scenario('bersihkan router', [clean({}, 'hapus', { status: 200, totalRemoved: 2 }, loose)]);
check('yang dihapus', removed('legacy'), removed('rust'));
if (!removed('legacy').includes('/ip/hotspot/user/remove =.id=*3')) weak('legacy removed nothing');
// A voucher that is not bound to a router is on every router. The legacy clean-up takes it for an orphan.
global = true;
forget();
for (const side of ['legacy', 'rust']) {
  await fetch(`${bases[side]}/api/hotspot/voucher/cleanup-mikrotik`, { method: 'POST', headers: { cookie: `next-auth.session-token=${JSON.parse((await import('node:fs')).readFileSync(process.env.COMPAT_FIXTURES, 'utf8')).tokens.admin.super}` } });
}
const gone = (side) => removed(side).includes('/ip/hotspot/user/remove =.id=*G');
if (gone('legacy')) console.log('ok   legacy removes a valid voucher that has no router'); else weak('legacy kept the voucher without a router');
check('rust membiarkan voucher tanpa router', false, gone('rust'));

// ── Templates ──
await seed('DELETE FROM voucher_templates');
const add = step('POST', '/api/voucher-templates');
const at = (id) => `/api/voucher-templates/${id}`;
const broken = [{ status: 500 }, { statusOnly: true }];
const HTML = `<style>.x{}</style>{include file="rad-template-header.tpl"} <h1>Atas</h1> {foreach $v as $vs}
<div>{$vs['code']} {if $vs['code'] eq $vs['secret']}SAMA{else}{$vs['secret']}{/if} {$vs['total']} {$_c['currency_code']} {number_format($vs['total'], 0, ',', '.')} {number_format($vs['total'],2,',','')}
{$vs['profile_name']}|{$vs['validity']}|{$vs['quota']}|{$vs['duration']}|{$vs['router_name']}|{$vs['router_shortname']}|{company_name}</div>
{/foreach} <p>Bawah</p> {include file="rad-template-footer.tpl"}`;
await scenario('template cetak', [
  nobody(step('GET', '/api/voucher-templates')(undefined, 'tanpa sesi')),
  step('GET', '/api/voucher-templates/presets')(undefined, 'bawaan'),
  step('POST', '/api/voucher-templates/presets')({ keys: ['mini-60'] }, 'pasang satu', { status: 200, success: true, 'installed.length': 1 }),
  step('POST', '/api/voucher-templates/presets')(undefined, 'pasang sisanya', { status: 200, 'skipped.length': 1 }),
  step('POST', '/api/voucher-templates/presets')(undefined, 'sudah semua', { status: 200, 'installed.length': 0 }),
  add({ name: 'x' }, 'tanpa isi', { status: 400 }),
  add({ name: 5, htmlTemplate: 'x' }, 'nama bukan teks', ...broken),
  add({ name: 'VS Uji', htmlTemplate: HTML, isDefault: true }, 'jadi bawaan', { status: 201 }, { save: { uji: 'id' } }),
  add({ name: 'VS Mati', htmlTemplate: 'tanpa tanda {$vs[\'code\']}', isActive: false }, 'nonaktif', { status: 201 }, { save: { mati: 'id' } }),
  step('GET', at('{{uji}}'))(undefined, 'satu', { status: 200 }),
  step('GET', at('tidak_ada'))(undefined, 'tidak ada', { status: 404 }),
  step('PUT', at('tidak_ada'))({ name: 'x' }, 'ubah: tidak ada', { status: 404 }),
  step('PUT', at('{{uji}}'))({ isActive: 'ya' }, 'ubah: salah jenis', ...broken),
  step('PUT', at('{{uji}}'))({ name: 'VS Ujian', htmlTemplate: '' }, 'ubah nama', { status: 200 }),
]);

// ── The printed page ──
const print = step('POST', '/api/hotspot/voucher/print-html');
const codes = ['vs-bebas', 'vs-a2', 'vs-a1', 'tidak-ada', 5];
await scenario('cetak', [
  nobody(print({ codes }, 'tanpa sesi')),
  print({}, 'tanpa kode', { status: 400 }),
  print({ codes, templateId: '{{mati}}' }, 'template nonaktif', { status: 404 }),
  print({ codes: ['tidak-ada'] }, 'voucher tidak ada', { status: 404 }),
  print({ codes }, 'A4', { status: 200, count: 3 }),
  print({ codes: ['vs-bebas'], paper: '58' }, '58 mm tanpa router'),
  print({ codes, paper: '80' }, '80 mm'),
  step('PUT', at('{{mati}}'))({ isActive: true, isDefault: true }, 'template tanpa tanda jadi bawaan', { status: 200 }),
  print({ codes }, 'template tanpa tanda'),
  step('DELETE', at('{{mati}}'))(undefined, 'hapus'),
  step('DELETE', at('{{mati}}'))(undefined, 'sudah dihapus', { status: 404 }),
]);
await compareTables(['voucher_templates'], { unordered: ['voucher_templates'] });
await finish();
