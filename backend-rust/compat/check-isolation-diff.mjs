// GET /api/pppoe/users/check-isolation on both backends, each on its own copy of the database.
import { finish, read, scenario, seed, weak } from './write-diff.mjs';

const old = '2025-02-01 03:00:00.000';
const [{ count }] = (await read('SELECT CAST(COUNT(*) AS CHAR) AS count FROM companies')).legacy;
if (count === '0') weak('no company row to render with');
await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('chis_plan', 'Paket <Isolir> CHIS', 100000, '${old}', '${old}', 20, 10, 'grp_chis', 'MONTHS', 1)`);
for (const [id, name, status] of [['iso', `Andi & "Budi"`, 'isolated'], ['on', 'Aktif', 'active']]) {
  await seed(`INSERT INTO pppoe_users (id, username, password, name, phone, status, profileId, subscriptionType, postpaidIsolirMode, connectionType, expiredAt, createdAt, updatedAt)
    VALUES ('chis_${id}', 'chis-${id}', 'x', '${name}', '6283900003', '${status}', 'chis_plan', 'PREPAID', 'DUE_DATE', 'PPPOE', '2025-03-01 20:00:00.000', '${old}', '${old}')`);
}
for (const [n, status, due, link] of [[1, 'PENDING', '2025-02-10', 'NULL'], [2, 'OVERDUE', '2025-01-10', "'https://bayar.example/p?a=1&b=2'"], [3, 'PAID', '2024-12-10', 'NULL']]) {
  await seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, dueDate, paymentLink, createdAt, updatedAt)
    VALUES ('chis_i${n}', 'CHIS-${n}', 'chis_iso', ${n}250000, '${status}', '${due}', ${link}, '${old}', '${old}')`);
}
await seed(`INSERT INTO radacct (acctsessionid, acctuniqueid, username, nasipaddress, acctstarttime, calledstationid, callingstationid, acctterminatecause, framedipaddress)
  VALUES ('chis-1', 'chis-uniq-1', 'chis-iso', '192.0.2.1', '2025-02-01 03:00:00', '', '', '', '10.99.0.7')`);
const fields = ['customerName', 'customerId', 'username', 'phoneNumber', 'profileName', 'area', 'address', 'expiredDate', 'gracePeriodEnd', 'totalUnpaid', 'rateLimit', 'paymentLink', 'qrCode', 'qrCodeImage', 'companyName', 'companyPhone', 'companyPhoneClean', 'companyEmail', 'companyWebsite', 'unknown'];
await seed(`INSERT INTO isolation_templates (id, name, type, message, isActive, createdAt, updatedAt)
  VALUES ('chis_tpl', 'CHIS', 'html_page', '${fields.map((f) => `<p>${f}={{ ${f} }}</p>`).join('')}', 1, '2000-01-01', '2000-01-01')`);
const kept = (await read('SELECT isolationHtmlTemplateId AS id FROM companies LIMIT 1')).legacy[0]?.id ?? null;
await seed(`UPDATE companies SET isolationHtmlTemplateId = 'chis_tpl'`);

const get = (query, note, expect) => ({ method: 'GET', path: `/api/pppoe/users/check-isolation?${query}`, actor: null, note, expect });
await scenario('isolation check', [
  get('', 'nothing asked', { status: 400 }),
  get('username=chis-none', 'unknown name', { status: 404 }),
  get('ip=10.99.0.200', 'unknown address', { status: 404 }),
  get('username=chis-on', 'not isolated', { status: 200, isolated: false }),
  get('username=chis-iso', 'isolated, by name', { status: 200, isolated: true, 'data.unpaidInvoices.length': 2 }),
  get('ip=10.99.0.7', 'isolated, by address', { status: 200, isolated: true }),
]);

await seed(`UPDATE companies SET isolationHtmlTemplateId = ${kept ? `'${kept}'` : 'NULL'}`);
await seed(`DELETE FROM isolation_templates WHERE id = 'chis_tpl'`);
await seed(`DELETE FROM radacct WHERE username = 'chis-iso'`);
await seed(`DELETE FROM invoices WHERE id LIKE 'chis%'`);
await seed(`DELETE FROM pppoe_users WHERE id LIKE 'chis%'`);
await seed(`DELETE FROM pppoe_profiles WHERE id = 'chis_plan'`);
await finish();
