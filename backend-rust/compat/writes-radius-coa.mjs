// GET and POST /api/radius/coa on both backends, each on its own copy of the database, with a stand-in `radclient`.
// Compared: the answers, the packets handed to radclient and the radacct rows. No real MikroTik or FreeRADIUS is
// involved, so this proves that Rust sends what Node sends, not that a router accepts it.
import { randomBytes } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { compareTables, compareTimes, finish, scenario, seed, weak } from './write-diff.mjs';

const old = '2026-01-01 00:00:00.000';
// Shared keys exist only in the throwaway databases and are made anew each run.
const made = () => randomBytes(9).toString('hex');

await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('coa_plan', 'Paket CoA', 100000, '${old}', '${old}', 20, 10, 'grp_coa', 'MONTHS', 1)`);
for (const [name, address] of [['ack', '192.0.2.221'], ['nak', '192.0.2.222'], ['half', '192.0.2.223'], ['mute', '192.0.2.224']]) {
  await seed(`INSERT INTO nas (id, name, nasname, shortname, ipAddress, username, password, port, secret, authMode, isActive, createdAt, updatedAt)
    VALUES ('coa_${name}', 'Router ${name}', '${address}', 'coa_${name}', '${address}', 'admin', '${made()}', 8728, '${made()}', 'local', 1, '${old}', '${old}')`);
}
const customer = async (name, address, ip = '10.8.0.1') => {
  await seed(`INSERT INTO pppoe_users (id, username, password, name, phone, status, profileId, createdAt, updatedAt)
    VALUES ('coa_${name}', 'coa-${name}', '${made()}', 'Pelanggan ${name}', '', 'active', 'coa_plan', '${old}', '${old}')`);
  if (address === null) return;
  await seed(`INSERT INTO radacct (acctsessionid, acctuniqueid, username, nasipaddress, acctstarttime, acctstoptime, calledstationid, callingstationid, acctterminatecause, framedipaddress)
    VALUES ('s-${name}', 'uq-coa-${name}', 'coa-${name}', '${address}', '${old}', NULL, '', '', '', '${ip}')`);
};
await customer('one', '192.0.2.221');
await customer('two', '192.0.2.222');
await customer('three', '192.0.2.223', '');
await customer('four', '192.0.2.224');
await customer('idle', null);
await customer('lost', '');

const path = '/api/radius/coa';
const post = (note, body, expect = { status: 200 }) => ({ method: 'POST', path, actor: 'super', note, body, expect });
await scenario('coa', [
  { method: 'GET', path, note: 'no session', expect: { status: 401 } },
  { method: 'POST', path, note: 'no session', body: { action: 'test-local' }, expect: { status: 401 } },
  { method: 'GET', path, actor: 'super', note: 'what is offered', expect: { status: 200, available: true } },
  { ...post('not JSON', '{', { status: 500 }), statusOnly: true },
  post('no action', {}, { status: 400 }),
  post('unknown action', { action: 'reboot' }, { status: 400 }),
  post('local test', { action: 'test-local' }, { success: true }),
  post('test without host', { action: 'test' }, { status: 400 }),
  post('test a router', { action: 'test', host: '192.0.2.221' }, { success: true }),
  post('test, refused', { action: 'test', host: '192.0.2.222' }, { success: false }),
  post('test, silent', { action: 'test', host: '192.0.2.224' }, { success: false }),
  post('test an unknown address', { action: 'test', host: '192.0.2.250' }, { success: true }),
  post('disconnect without name', { action: 'disconnect' }, { status: 400 }),
  post('disconnect, no session', { action: 'disconnect', username: 'coa-idle' }, { status: 404 }),
  post('disconnect, router unknown', { action: 'disconnect', username: 'coa-lost' }, { status: 404 }),
  post('disconnect refused', { action: 'disconnect', username: 'coa-two' }, { success: false }),
  post('update without name', { action: 'update' }, { status: 400 }),
  post('update without attributes', { action: 'update', username: 'coa-one' }, { status: 400 }),
  post('update, no session', { action: 'update', username: 'coa-idle', attributes: { rateLimit: '1M/1M' } }, { status: 404 }),
  post('update rate', { action: 'update', username: 'coa-one', attributes: { rateLimit: '5M/2M', groupName: 'g1' } }, { action: 'coa' }),
  post('update speeds', { action: 'update', username: 'coa-one', attributes: { downloadSpeed: 8, uploadSpeed: 4 } }, { action: 'coa' }),
  post('update nothing usable', { action: 'update', username: 'coa-one', attributes: {} }, { action: 'coa' }),
  post('update falls back', { action: 'update', username: 'coa-three', attributes: { rateLimit: '1M/1M' } }, { action: 'disconnect', success: true }),
  post('update, no fallback', { action: 'update', username: 'coa-two', attributes: { rateLimit: '1M/1M' }, fallbackToDisconnect: false }, { action: 'none' }),
  post('update silent router', { action: 'update', username: 'coa-four', attributes: { rateLimit: '1M/1M' } }, { success: false }),
  post('sync without profile', { action: 'sync-profile' }, { status: 400 }),
  post('sync unknown profile', { action: 'sync-profile', profileId: 'coa_none' }, { status: 404 }),
  post('sync a profile', { action: 'sync-profile', profileId: 'coa_plan' }, { totalUsers: 6, activeSessions: 4 }),
  post('disconnect', { action: 'disconnect', username: 'coa-one' }, { success: true }),
  post('disconnect again', { action: 'disconnect', username: 'coa-one' }, { status: 404 }),
]);

const packets = (side) => readFileSync(`${process.env.RADCLIENT_LOGS}/${side}`, 'utf8').split('--end--\n').filter(Boolean);
const [legacy, rust] = [packets('legacy'), packets('rust')];
if (legacy.length < 15) weak(`only ${legacy.length} packets from the legacy backend`);
// The shared keys differ per run but not per side, so the lines are compared whole and never printed.
if (JSON.stringify(legacy) === JSON.stringify(rust)) console.log(`ok   the same ${legacy.length} radclient calls, in order`);
else weak(`radclient calls differ: legacy ${legacy.length}, rust ${rust.length}, first difference at ${legacy.findIndex((p, i) => p !== rust[i])}`);

await compareTables(['radacct']);
await compareTimes('radacct', 'acctuniqueid', ['acctstoptime'], { where: `username LIKE 'coa-%'` });
await finish();
