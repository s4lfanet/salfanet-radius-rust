// A customer's add-ons on both backends, each on its own copy of the database.
import { check, finish, read, remember, scenario, seed } from './write-diff.mjs';

const old = '2025-02-01 03:00:00.000';
await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('adon_plan', 'Paket Tambahan ADON', 100000, '${old}', '${old}', 20, 10, 'grp_adon', 'MONTHS', 1)`);
await seed(`INSERT INTO pppoe_users (id, username, password, name, phone, status, profileId, subscriptionType, postpaidIsolirMode, connectionType, createdAt, updatedAt)
  VALUES ('adon_u', 'adon-user', 'x', 'Tambahan', '6283900002', 'active', 'adon_plan', 'PREPAID', 'DUE_DATE', 'PPPOE', '${old}', '${old}')`);
for (const [id, price, recurring, active] of [['adon_month', 25000, 1, 1], ['adon_once', 150000, 0, 1], ['adon_off', 1000, 1, 0]]) {
  await seed(`INSERT INTO addon_types (id, name, description, price, isRecurring, isActive, createdAt, updatedAt)
    VALUES ('${id}', '${id}', NULL, ${price}, ${recurring}, ${active}, '${old}', '${old}')`);
}
for (const [n, status, due] of [[1, 'PENDING', '2031-01-10'], [2, 'PAID', '2031-02-10'], [3, 'OVERDUE', '2020-01-10']]) {
  await seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, dueDate, createdAt, updatedAt)
    VALUES ('adon_i${n}', 'ADON-${n}', 'adon_u', 100000, '${status}', '${due}', '${old}', '${old}')`);
}

const path = '/api/pppoe/users/adon_u/addons';
const post = (body, note, expect, extra = {}) => ({ method: 'POST', path, actor: 'super', body, note, expect, future: ['startDate'], ...extra });
const get = (note, expect) => ({ method: 'GET', path, actor: 'super', note, expect, ignore: ['id'], future: ['startDate'] });
const bills = async (label) => {
  const invoices = await read(`SELECT id, CAST(amount AS CHAR) AS amount, CAST(addonAmount AS CHAR) AS extra FROM invoices WHERE userId = 'adon_u' ORDER BY id`);
  check(`${label}: invoices`, invoices.legacy, invoices.rust);
  const lines = await read(`SELECT invoice_id, addon_type_id, addonName, CAST(amount AS CHAR) AS amount FROM invoice_addons WHERE invoice_id LIKE 'adon%' ORDER BY invoice_id, addon_type_id`);
  check(`${label}: invoice lines`, lines.legacy, lines.rust);
};

await scenario('add-ons: refused', [
  get('nothing yet', { status: 200, 'addons.length': 0 }),
  post({}, 'no type', { status: 400 }),
  post({ addonTypeId: 'adon_none' }, 'unknown type', { status: 404 }),
  post({ addonTypeId: 'adon_off' }, 'switched off', { status: 400 }),
  post({ addonTypeId: 'adon_month', priceOverride: '5000' }, 'price as text', { status: 500 }),
  { method: 'POST', path: '/api/pppoe/users/adon_none/addons', actor: 'super', body: { addonTypeId: 'adon_month' }, note: 'unknown customer', expect: { status: 404 } },
  { method: 'POST', path, actor: 'viewer', body: { addonTypeId: 'adon_month' }, note: 'viewer' },
  { method: 'GET', path, actor: null, note: 'signed out', expect: { status: 401 } },
  { method: 'DELETE', path: '/api/customer-addons/adon_none', actor: 'super', note: 'unknown add-on', expect: { status: 404 } },
]);
await scenario('add-ons: added', [
  post({ addonTypeId: 'adon_month', startDate: '2030-12-15', notes: '  antena  ' }, 'monthly', { status: 201 }, { ignore: ['id'] }),
  post({ addonTypeId: 'adon_month', priceOverride: 30000, startDate: '2030-12-20T05:00:00.000Z' }, 'the same type again', { status: 201 }, { ignore: ['id'] }),
  post({ addonTypeId: 'adon_once', priceOverride: null, startDate: '2030-11-01' }, 'once only', { status: 201 }, { ignore: ['id'] }),
  get('listed', { status: 200, 'addons.length': 3 }),
]);
await bills('after adding');

await remember('month', `SELECT id FROM customer_addons WHERE pppoe_user_id = 'adon_u' AND addon_type_id = 'adon_month' AND priceOverride IS NULL`);
const stop = (note, expect) => ({ method: 'DELETE', path: '/api/customer-addons/{{month}}', actor: 'super', note, expect });
await scenario('add-ons: stopped', [
  stop('stops it', { status: 200, success: true }),
  stop('already stopped', { status: 400 }),
]);
await bills('after stopping');

await seed(`DELETE FROM invoice_addons WHERE invoice_id LIKE 'adon%'`);
await seed(`DELETE FROM customer_addons WHERE pppoe_user_id = 'adon_u'`);
await seed(`DELETE FROM invoices WHERE id LIKE 'adon%'`);
await seed(`DELETE FROM addon_types WHERE id LIKE 'adon%'`);
await seed(`DELETE FROM pppoe_users WHERE id = 'adon_u'`);
await seed(`DELETE FROM pppoe_profiles WHERE id = 'adon_plan'`);
await finish();
