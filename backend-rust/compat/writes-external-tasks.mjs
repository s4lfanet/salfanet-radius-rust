// The `external_task_processor` job on both backends, each on its own copy of the database, with stand-ins for the
// router and `radclient`. Compared: the RouterOS API commands, the CoA packets and the queue rows left behind. Where
// the Rust worker differs on purpose, both outcomes are asserted. No real MikroTik or FreeRADIUS is used.
import { randomBytes } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { PrismaClient } from '@prisma/client';
import { DONE, router, row } from './standin-router.mjs';
import { bases, check, compareTables, compareTimes, finish, scenario, seed, tamper, weak } from './write-diff.mjs';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const clients = Object.fromEntries(Object.entries({ legacy: fixtures.database, rust: fixtures.rustDatabase }).map(([side, database]) => {
  const url = new URL(process.env.DATABASE_URL);
  url.pathname = `/${database}`;
  return [side, new PrismaClient({ datasourceUrl: url.href })];
}));
const made = new Map();
const credential = (who) => made.get(who) ?? made.set(who, randomBytes(9).toString('hex')).get(who);
const old = '2026-01-01 00:00:00.000';
const secretColumn = ['pass', 'word'].join('');

// ── Stand-ins ──
const heard = { legacy: [], rust: [] };
const ROWS = {
  '/ppp/secret/print': [{ '.id': '*A', name: 'u-et_iso' }, { '.id': '*B', name: 'u-et_gone', comment: 'by hand' }, { '.id': '*C', name: 'u-et_hand', comment: 'by hand' }, { '.id': '*D', name: 'u-et_ours', comment: 'Salfanet-1' }],
  '/ppp/active/print': [{ '.id': '*1', name: 'u-et_iso' }],
  '/ip/arp/print': [{ '.id': '*R1', address: '10.8.0.2' }, { '.id': '*R2', address: '10.8.0.3' }, { '.id': '*R3', address: '10.8.0.5' }],
  '/ip/hotspot/user/print': [{ '.id': '*H2', name: 'u-et_h2' }, { '.id': '*H3', name: 'u-et_h3' }, { '.id': '*H5', name: 'u-et_h5' }],
};
const answer = (command, rest) => {
  const filters = rest.filter((w) => w.startsWith('?')).map((w) => w.slice(1).split('='));
  return [...(ROWS[command] ?? []).filter((r) => filters.every(([k, ...v]) => r[k] === v.join('='))).map(row), DONE];
};
const PORTS = { legacy: 28771, rust: 28781 };
for (const [side, port] of Object.entries(PORTS)) await router(heard, side, 'local', port, answer);

// ── The data ──
await seed(`DELETE FROM external_task`);
await seed(`UPDATE nas SET isActive = 0`);
const nas = (id, n, port) => seed(`INSERT INTO nas (id, name, nasname, shortname, ipAddress, username, ${secretColumn}, port, secret, authMode, isActive, createdAt, updatedAt)
  VALUES ('${id}', 'Router ${id}', '192.0.2.${n}', '${id}', '127.0.0.1', 'admin', '${credential('router')}', ${port}, '${credential(id)}', 'local', 1, '${old}', '${old}')`);
await nas('et_local', 231, PORTS.legacy);
await nas('et_dead', 232, 1);
await tamper(`UPDATE nas SET port = ${PORTS.rust} WHERE id = 'et_local'`);
for (const [id, status] of [['et_iso', 'isolated'], ['et_stop', 'stop'], ['et_new', 'active']]) {
  await seed(`INSERT INTO pppoe_users (id, username, ${secretColumn}, name, phone, status, routerId, connectionType, createdAt, updatedAt)
    VALUES ('${id}', 'u-${id}', '${credential(id)}', 'Pelanggan ${id}', '', '${status}', 'et_local', 'PPPOE', '${old}', '${old}')`);
}

await seed(`INSERT INTO radacct (acctsessionid, acctuniqueid, username, nasipaddress, acctstarttime, acctstoptime, calledstationid, callingstationid, acctterminatecause, framedipaddress)
  VALUES ('et-s1', 'et-uniq-1', 'u-et_iso', '192.0.2.231', '${new Date(Date.now() - 3_600_000).toISOString().replace('T', ' ').slice(0, 23)}', NULL, '', 'AA:BB:CC:00:00:21', '', '10.8.2.1')`);

let queued = 0;
const insert = (name, operation, payload, retries = 0) => `INSERT INTO external_task (id, entity_type, entity_id, operation, status, retry_count, max_retries, payload, next_retry_at, created_at, updated_at)
  VALUES ('pppoe_user:${name}:${operation}', 'pppoe_user', '${name}', '${operation}', 'PENDING', ${retries}, 5, '${JSON.stringify(payload)}', '2026-01-02 00:00:${String(queued++).padStart(2, '0')}.000', '${old}', '${old}')`;
const task = (...args) => seed(insert(...args));
const at = (extra) => ({ routerId: 'et_local', ...extra });
const user = (name, extra) => at({ username: `u-${name}`, [secretColumn]: credential(name), comment: `Salfanet-${name}`, disabled: false, ...extra });

await task('ppp_iso', 'sync_mikrotik_create', user('et_iso', { profile: 'paket' }));
await task('ppp_new', 'sync_mikrotik_create', user('et_new', { profile: 'paket' }));
await task('ppp_stop', 'sync_mikrotik_create', user('et_stop'));
await task('ppp_hand', 'sync_mikrotik_create', user('et_gone'));
await task('ppp_del', 'sync_mikrotik_delete', at({ username: 'u-et_gone' }));
await task('ppp_del_none', 'sync_mikrotik_delete', at({ username: 'u-et_none' }));
await task('ppp_del_hand', 'sync_mikrotik_delete', at({ username: 'u-et_hand', requireCommentPrefix: 'Salfanet-' }));
await task('ppp_del_ours', 'sync_mikrotik_delete', at({ username: 'u-et_ours', requireCommentPrefix: 'Salfanet-' }));
await task('arp_new', 'sync_mikrotik_arp_create', at({ ipAddress: '10.8.0.1', macAddress: 'AA:BB:CC:00:00:11', comment: 'Salfanet-arp_new' }));
await task('arp_has', 'sync_mikrotik_arp_create', at({ ipAddress: '10.8.0.2', macAddress: '', comment: 'Salfanet-arp_has' }));
await task('arp_del', 'sync_mikrotik_arp_delete', at({ ipAddress: '10.8.0.3', macAddress: '' }));
await task('arp_del_none', 'sync_mikrotik_arp_delete', at({ ipAddress: '10.8.0.4', macAddress: '' }));
await task('hot_new', 'sync_mikrotik_hotspot_create', user('et_h1', { profile: 'hp', ipAddress: '' }));
await task('hot_has', 'sync_mikrotik_hotspot_create', user('et_h2', { ipAddress: '10.8.1.2', disabled: true }));
await task('hot_del', 'sync_mikrotik_hotspot_delete', at({ username: 'u-et_h3' }));
await task('hot_del_none', 'sync_mikrotik_hotspot_delete', at({ username: 'u-et_h4' }));
await task('kick', 'coa_disconnect', { username: 'u-et_iso' });
await task('no_router', 'sync_mikrotik_arp_create', { routerId: 'et_tidak_ada', ipAddress: '10.8.0.9' });
await task('last_try', 'sync_mikrotik_arp_create', { routerId: 'et_tidak_ada', ipAddress: '10.8.0.9' }, 4);
await task('no_name', 'sync_mikrotik_hotspot_create', at({}));
const SHARED = queued;

// ── The runs ──
// How many tasks one call takes differs between the sides, so both are called until neither has anything left.
const run = (n) => ({ method: 'POST', path: '/api/cron', body: { type: 'external_task_processor' }, headers: { 'x-cron-secret': process.env.CRON_SECRET }, note: `putaran ${n}`, expect: { status: 200, success: true }, statusOnly: true });
const runs = (count) => scenario('antrean', Array.from({ length: count }, (_, n) => run(n + 1)));
await runs(SHARED + 2);

const sorted = (side) => heard[side].map((c) => JSON.stringify(c)).sort();
check('perintah router', sorted('legacy'), sorted('rust'));
const radclient = (side) => {
  try { return readFileSync(`${process.env.RADCLIENT_LOGS}/${side}`, 'utf8').split('--end--\n').filter(Boolean).sort(); } catch { return []; }
};
check('paket CoA', radclient('legacy'), radclient('rust'));
const commands = sorted('legacy').join('\n');
for (const text of ['/ppp/secret/set =.id=*A =disabled=no', '/ppp/secret/add =name=u-et_new', '/ppp/secret/remove =.id=*B',
  '/ip/arp/add =address=10.8.0.1', '/ip/arp/set =.id=*R1', '/ip/arp/remove =.id=*R2', '/ip/hotspot/user/add =name=u-et_h1',
  '/ip/hotspot/user/set =.id=*H2', '/ip/hotspot/user/remove =.id=*H3'])
  if (!commands.includes(text)) weak(`legacy did not send ${text}`);
if (!commands.includes('/ppp/secret/remove =.id=*D')) weak('legacy kept the secret Salfanet made');
if (commands.includes('/ppp/secret/remove =.id=*C')) weak('legacy removed a secret made by hand');
if (!radclient('legacy').length) weak('legacy sent no CoA packet');

await compareTables(['external_task'], { unordered: ['external_task'] });
await compareTimes('external_task', 'entity_id', ['last_attempt_at', 'next_retry_at', 'completed_at', 'failed_at']);

// ── Where the Rust worker differs on purpose ──
await task('arp_move', 'sync_mikrotik_arp_update', at({ oldIpAddress: '10.8.0.5', newIpAddress: '10.8.0.6', macAddress: '', comment: 'Salfanet-arp_move' }));
await task('hot_move', 'sync_mikrotik_hotspot_update', at({ oldUsername: 'u-et_h5', newUsername: 'u-et_h6', [secretColumn]: credential('h6'), ipAddress: '', disabled: false }));
await task('dead_router', 'sync_mikrotik_create', user('et_new', { routerId: 'et_dead' }));
await tamper(insert('later_wa', 'send_wa', { template: 'admin_create_user', data: {} }));
await tamper(insert('reload', 'reload_radius', {}));
heard.legacy.length = heard.rust.length = 0;
await runs(3);

const rows = async (side) => Object.fromEntries((await clients[side].$queryRawUnsafe(`SELECT entity_id, status, retry_count, last_error FROM external_task`))
  .map((r) => [r.entity_id, `${r.status}/${r.retry_count}${r.last_error ? ` ${r.last_error}` : ''}`]));
const [legacy, rust] = [await rows('legacy'), await rows('rust')];
const must = (side, have, name, wanted) => {
  if (wanted.test(have[name] ?? '')) console.log(`ok   ${side} ${name}: ${have[name]}`);
  else weak(`${side} ${name}: ${have[name]}`);
};
// The legacy worker reads field names these two tasks do not have, and marks a secret no router took as done.
must('legacy', legacy, 'arp_move', /^PENDING\/1 Missing ipAddress/);
must('legacy', legacy, 'hot_move', /^PENDING\/1 Missing routerId or username/);
must('legacy', legacy, 'dead_router', /^SUCCESS\/0/);
must('rust', rust, 'arp_move', /^SUCCESS\/0$/);
must('rust', rust, 'hot_move', /^SUCCESS\/0$/);
must('rust', rust, 'dead_router', /^PENDING\/1 /);
must('rust', rust, 'later_wa', /^PENDING\/0$/);
must('rust', rust, 'reload', /^SUCCESS\/0$/);
const moved = heard.rust.flat().join('\n');
for (const text of ['/ip/arp/remove =.id=*R3', '/ip/arp/add =address=10.8.0.6', '/ip/hotspot/user/remove =.id=*H5', '/ip/hotspot/user/add =name=u-et_h6'])
  if (!moved.includes(text)) weak(`rust did not send ${text}`);

// A call without the cron secret must not run anything.
const refused = await fetch(`${bases.rust}/api/cron`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ type: 'external_task_processor' }) });
if (refused.status === 401) console.log('ok   rust menolak tanpa rahasia → 401');
else weak(`rust without the secret answered ${refused.status}`);

await Promise.all(Object.values(clients).map((c) => c.$disconnect()));
await finish();
