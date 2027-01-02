// The PPPoE monitor scripts of a router on both backends, each with its own stand-in router, which keeps the
// profile scripts it is given.
import { DONE, router, row } from './standin-router.mjs';
import { check, finish, read, scenario, seed, tamper, weak } from './write-diff.mjs';

const PORTS = { legacy: 18761, rust: 18762 };
const heard = { legacy: [], rust: [] };
const profiles = {};
for (const [side, port] of Object.entries(PORTS)) {
  profiles[side] = [
    { '.id': '*0', name: 'default', 'on-up': '', 'on-down': '' },
    { '.id': '*1', name: 'paket', 'on-up': ':log info "naik"', 'on-down': ':log info "turun"' },
    { '.id': '*2', name: 'lama', 'on-up': '# salfanet-pppoe-monitor\nlama\n# end-salfanet-pppoe-monitor\n:log info "sesudah"', 'on-down': '' },
  ];
  await router(heard, side, 'monitor', port, (command, words) => {
    if (command === '/ppp/profile/print') return [...profiles[side].map(row), DONE];
    if (command === '/ppp/profile/set') {
      const given = Object.fromEntries(words.map((w) => [w.slice(1, w.indexOf('=', 1)), w.slice(w.indexOf('=', 1) + 1)]));
      Object.assign(profiles[side].find((p) => p['.id'] === given['.id']), given);
    }
    return [DONE];
  });
}

const now = '2026-03-01 03:00:00.000';
const { legacy: before } = await read(`SELECT id, baseUrl FROM companies LIMIT 1`);
await seed(`UPDATE companies SET baseUrl = 'https://billing.contoh.test/'`);
const nas = (id, name, address, user, port) =>
  `('${id}', '${name}', '${address}', '${id}', 'mikrotik', 'x', '127.0.0.1', '${user}', 'x', ${port}, 'local', 1, '${now}', '${now}')`;
await seed(`INSERT INTO nas (id, name, nasname, shortname, type, secret, ipAddress, username, password, port, authMode, isActive, createdAt, updatedAt)
  VALUES ${nas('pmon_r1', 'Router Pantau #1', '127.0.0.9', 'x', PORTS.legacy)}, ${nas('pmon_r2', 'Router Mati', '127.0.0.10', 'x', 1)}, ${nas('pmon_r3', 'Router Tanpa Login', '127.0.0.11', '', 1)}`);
await tamper(`UPDATE nas SET port = ${PORTS.rust} WHERE id = 'pmon_r1'`);

const step = (note, method, id, status = 200, actor = 'super') => ({ method, path: `/api/network/routers/${id}/pppoe-monitor`, actor, note, expect: { status } });
await scenario('pemantau pppoe', [
  ...['GET', 'POST', 'DELETE'].map((method) => step(`tanpa sesi ${method}`, method, 'pmon_r1', 401, null)),
  ...['GET', 'POST', 'DELETE'].map((method) => step(`viewer ${method}`, method, 'pmon_r1', 403, 'viewer')),
  step('sebelum', 'GET', 'pmon_r1'), step('pasang', 'POST', 'pmon_r1'), step('pasang lagi', 'POST', 'pmon_r1'), step('sesudah', 'GET', 'pmon_r1'),
  step('tanpa login', 'GET', 'pmon_r3', 502), step('tak dikenal', 'POST', 'pmon_tidak_ada', 502),
]);
const scripts = (side) => profiles[side].map((p) => [p.name, p['on-up'], p['on-down']]);
check('skrip terpasang', scripts('legacy'), scripts('rust'));
if (!profiles.legacy.every((p) => p['on-up'].includes('/api/monitoring/pppoe-event?t='))) weak('legacy installed nothing');

await scenario('pemantau pppoe: lepas', [
  step('lepas', 'DELETE', 'pmon_r1'), step('lepas lagi', 'DELETE', 'pmon_r1'),
  // The text of a failed connection differs between the two libraries.
  { ...step('router mati', 'GET', 'pmon_r2', 502), statusOnly: true },
]);
check('skrip sesudah dilepas', scripts('legacy'), scripts('rust'));
const asked = (side) => heard[side].map((c) => c.filter((line) => line.startsWith('/ppp/'))).filter((c) => c.length);
check('perintah router', asked('legacy'), asked('rust'));

await seed(`DELETE FROM nas WHERE id LIKE 'pmon%'`);
if (before.length) await seed(`UPDATE companies SET baseUrl = '${before[0].baseUrl ?? ''}'`);
await finish();
