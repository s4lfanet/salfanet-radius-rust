// /api/pppoe/customers on both backends, each on its own copy of the database: list, one customer, create, change,
// delete, and the rows left behind.
import { compareTables, finish, mask, scenario, seed } from './write-diff.mjs';

mask(/PC[1-9]\d{7}\b/g, 'PC<number>'); // generated customer numbers
const old = (day) => `2025-02-0${day} 03:00:00.000`;

// Earlier scripts leave a three-letter prefix behind, which makes every generated number too long for its column.
await seed('CREATE TABLE pcus_keep_company AS SELECT id, customerIdPrefix, updatedAt FROM companies');
const prefix = (value) => seed(`UPDATE companies SET customerIdPrefix = '${value}'`);
await prefix('PC');

await seed(`INSERT INTO pppoe_areas (id, name, isActive, createdAt, updatedAt) VALUES ('pcus_area', 'Area Pelanggan PCUS', 1, '${old(1)}', '${old(1)}')`);
await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('pcus_plan', 'Paket Pelanggan PCUS', 100000, '${old(1)}', '${old(1)}', 20, 10, 'grp_pcus', 'MONTHS', 1)`);
const customer = (n, name, phone, active, area) => seed(`INSERT INTO pppoe_customers (id, customerId, name, phone, email, isActive, areaId, createdAt, updatedAt)
  VALUES ('pcus_${n}', 'PC00000${n}', '${name}', '${phone}', 'pc${n}@example.test', ${active}, ${area ? `'pcus_area'` : 'NULL'}, '${old(n)}', '${old(n)}')`);
await customer(1, 'Budi PC', '62810000001', 1, true); // both lines online
await customer(2, 'Sari PC', '62810000002', 1, false); // one of two online
await customer(3, 'Tono 100% PC', '62810000003', 0, true); // no line
const line = (n, owner, user) => seed(`INSERT INTO pppoe_users (id, username, password, name, phone, status, profileId, subscriptionType, postpaidIsolirMode, connectionType, pppoe_customer_id, customer_id, expiredAt, createdAt, updatedAt)
  VALUES ('pcus_u${n}', '${user}', 'x', 'Line ${n}', '628200${n}', 'active', 'pcus_plan', 'PREPAID', 'DUE_DATE', 'PPPOE', '${owner}', ${n === 1 ? `'PCLINE1'` : 'NULL'}, ${n === 1 ? `'${old(9)}'` : 'NULL'}, '${old(n)}', '${old(n)}')`);
await line(1, 'pcus_1', 'pcus-line-1');
await line(2, 'pcus_1', 'pcus-line-2');
await line(3, 'pcus_2', 'pcus-line-3');
await line(4, 'pcus_2', 'pcus-line-4');
for (const [n, user] of [[1, 'pcus-line-1'], [2, 'pcus-line-2'], [3, 'pcus-line-3']]) {
  await seed(`INSERT INTO radacct (acctsessionid, acctuniqueid, username, nasipaddress, acctstarttime, calledstationid, callingstationid, acctterminatecause, framedipaddress)
    VALUES ('pcus-${n}', 'pcus-uniq-${n}', '${user}', '192.0.2.1', '${old(n)}', '', '', '', '10.0.0.${n}')`);
}

const BASE = '/api/pppoe/customers';
const get = (query, note, expect) => ({ method: 'GET', path: `${BASE}?${query}`, actor: 'super', note, expect });
// The two backends make their row ids differently.
const post = (body, note, status) => ({ method: 'POST', path: BASE, actor: 'super', body, note, expect: { status }, ignore: status === 201 ? ['id'] : [] });
const put = (body, note, status) => ({ method: 'PUT', path: BASE, actor: 'super', body, note, expect: { status } });
const del = (query, note, status) => ({ method: 'DELETE', path: `${BASE}?${query}`, actor: 'super', note, expect: { status } });

await scenario('reading customers', [
  get('', 'everything', { status: 200 }),
  get('search=PC', 'search', { status: 200, 'customers.length': 3 }),
  get('search=100%25', 'a percent sign is a wildcard', { status: 200 }),
  get('search=pc2@example', 'by e-mail', { status: 200, 'customers.length': 1 }),
  get('search=PC&status=inactive', 'inactive', { status: 200, 'customers.length': 1 }),
  get('search=PC&status=active&session=online', 'online', { status: 200, 'customers.length': 2 }),
  get('search=PC&session=offline', 'offline', { status: 200, 'customers.length': 1 }),
  get('id=pcus_1', 'one with lines', { status: 200, 'customer.pppoeUsers.length': 2 }),
  get('id=pcus_3', 'one without', { status: 200 }),
  get('id=pcus_none', 'unknown', { status: 404 }),
  { method: 'GET', path: BASE, actor: null, note: 'signed out', expect: { status: 401 } },
  { method: 'GET', path: BASE, actor: 'viewer', note: 'viewer' },
]);

await scenario('creating customers', [
  post({ name: '  Andi PC  ', phone: '62810000010', email: ' andi@example.test ', address: '  ', areaId: 'pcus_area' }, 'new', 201),
  post({ name: 'Own number', phone: '62810000011', customerId: 'PCOWN1', areaId: '' }, 'own number', 201),
  post({ name: 'Taken number', phone: '62810000012', customerId: 'PC000001' }, 'a used number is replaced', 201),
  post({ name: 'Again', phone: '62810000001' }, 'phone in use', 409),
  post({ name: 'No phone' }, 'no phone', 400),
  post({ name: 5, phone: '62810000013' }, 'name not text', 500),
  post({ name: 'E', phone: '62810000014', email: 0 }, 'e-mail not text', 500),
  post({ name: 'Long', phone: '62810000015', customerId: 'PC-TOO-LONG-NUMBER' }, 'number too long', 500),
  { method: 'POST', path: BASE, actor: 'viewer', body: { name: 'V', phone: '62810000016' }, note: 'viewer' },
]);

// A known fault of the legacy route, kept: prefix and eight digits do not fit in ten characters.
await prefix('PC-');
await scenario('a three-letter prefix', [post({ name: 'Prefix', phone: '62810000017' }, 'number does not fit', 500)]);

await scenario('changing and deleting customers', [
  put({ id: 'pcus_3', name: 'Tono Baru', isActive: true, areaId: null }, 'rename, activate, no area', 200),
  put({ id: 'pcus_3', phone: ' 62810000033 ', email: 't@example.test' }, 'phone', 200),
  put({ id: 'pcus_3' }, 'nothing but the id clears the optional fields', 200),
  put({ id: 'pcus_3', phone: '62810000001' }, 'phone of another', 409),
  put({ id: 'pcus_3', isActive: 'yes' }, 'flag not boolean', 500),
  put({ id: 'pcus_none', name: 'X' }, 'unknown', 404),
  put({ name: 'X' }, 'no id', 400),
  del('id=pcus_1', 'has lines', 400),
  del('id=pcus_3', 'delete', 200),
  del('id=pcus_3', 'again', 404),
  del('', 'no id', 400),
]);
await compareTables(['pppoe_customers']);

await seed(`DELETE FROM radacct WHERE acctsessionid LIKE 'pcus-%'`);
await seed(`DELETE FROM pppoe_users WHERE id LIKE 'pcus%'`);
await seed('DELETE FROM pppoe_customers');
await seed('UPDATE companies c JOIN pcus_keep_company k ON k.id = c.id SET c.customerIdPrefix = k.customerIdPrefix, c.updatedAt = k.updatedAt');
await seed('DROP TABLE pcus_keep_company');
await seed(`DELETE FROM pppoe_profiles WHERE id = 'pcus_plan'`);
await seed(`DELETE FROM pppoe_areas WHERE id = 'pcus_area'`);
await finish();
