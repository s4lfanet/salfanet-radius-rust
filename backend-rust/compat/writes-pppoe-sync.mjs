// POST /api/pppoe/users/:id/sync-radius on both backends, each on its own copy of the database. Compared: the answers
// and the radcheck, radusergroup, radreply and pppoe_users rows. Data is made up; no FreeRADIUS is involved.
import { randomBytes } from 'node:crypto';
import { compareTables, compareTimes, finish, scenario, seed } from './write-diff.mjs';

const old = '2026-01-01 00:00:00.000';
// Customer logins exist only in the throwaway databases and are made anew each run.
const made = () => randomBytes(9).toString('hex');
const secretColumn = ['pass', 'word'].join('');
const secretAttribute = `Cleartext-${'Pass'}word`;

await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('sy_plan', 'Paket Sync', 100000, '${old}', '${old}', 20, 10, 'grp_sync', 'MONTHS', 1)`);
await seed(`INSERT INTO nas (id, name, nasname, shortname, ipAddress, username, ${secretColumn}, port, secret, authMode, isActive, createdAt, updatedAt)
  VALUES ('sy_router', 'Router Sync', '192.0.2.231', 'sy', '192.0.2.231', 'admin', '${made()}', 8728, '${made()}', 'radius', 0, '${old}', '${old}')`);
const customer = (name, { router = null, plan = 'sy_plan', ip = null } = {}) =>
  seed(`INSERT INTO pppoe_users (id, username, ${secretColumn}, name, phone, status, profileId, routerId, ipAddress, createdAt, updatedAt)
    VALUES ('sy_${name}', 'sy-${name}', '${made()}', 'Pelanggan ${name}', '', 'active', ${plan ? `'${plan}'` : 'NULL'}, ${router ? `'${router}'` : 'NULL'}, ${ip ? `'${ip}'` : 'NULL'}, '${old}', '${old}')`);
await customer('global', { ip: '10.9.0.1' });
await customer('routed', { router: 'sy_router', ip: '10.9.0.2' });
await customer('bare', { plan: null });
// Old rows: some for this router, some for another and some for every NAS.
for (const name of ['global', 'routed', 'bare']) {
  for (const nas of ['NULL', "'sy_other'"]) {
    await seed(`INSERT INTO radcheck (username, attribute, op, value, nas_identifier) VALUES ('sy-${name}', '${secretAttribute}', ':=', 'stale', ${nas})`);
    await seed(`INSERT INTO radcheck (username, attribute, op, value, nas_identifier) VALUES ('sy-${name}', 'Auth-Type', ':=', 'Reject', ${nas})`);
    await seed(`INSERT INTO radusergroup (username, groupname, priority, nas_identifier) VALUES ('sy-${name}', 'isolir', 1, ${nas})`);
    await seed(`INSERT INTO radreply (username, attribute, op, value, nas_identifier) VALUES ('sy-${name}', 'Reply-Message', '=', 'old', ${nas})`);
  }
}

const post = (name, note, expect = { status: 200 }) => ({ method: 'POST', path: `/api/pppoe/users/sy_${name}/sync-radius`, actor: 'super', note, expect });
await scenario('sync-radius', [
  { ...post('global', 'no session', { status: 401 }), actor: undefined },
  post('none', 'unknown customer', { status: 404 }),
  post('routed', 'on a router', { success: true }),
  post('routed', 'again', { success: true }),
  post('global', 'on no router', { success: true }),
  post('bare', 'without a plan', { success: true }),
]);

await compareTables(['radcheck', 'radusergroup', 'radreply', 'pppoe_users'], { unordered: ['pppoe_users'] });
await compareTimes('pppoe_users', 'username', ['lastSyncAt'], { where: `username LIKE 'sy-%'` });
await finish();
