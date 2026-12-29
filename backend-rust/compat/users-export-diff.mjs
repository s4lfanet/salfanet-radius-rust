// GET /api/pppoe/users/export on both backends, each on its own copy of the database. Compared: the PDF table
// as sent, and the sheet name, cells and headers of the Excel file (widths and styling are the library's own).
import { readFileSync } from 'node:fs';
import { inflateRawSync } from 'node:zlib';
import { check, finish, scenario, seed, weak } from './write-diff.mjs';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const old = '2025-02-01 03:00:00.000';

await seed(`INSERT INTO pppoe_profiles (id, name, price, createdAt, updatedAt, downloadSpeed, uploadSpeed, groupName, validityUnit, validityValue)
  VALUES ('uxpo_plan', 'Paket Ekspor UXPO', 100000, '${old}', '${old}', 20, 10, 'grp_uxpo', 'MONTHS', 1)`);
await seed(`INSERT INTO pppoe_areas (id, name, createdAt, updatedAt) VALUES ('uxpo_area', 'Area UXPO', '${old}', '${old}')`);
await seed(`INSERT INTO installers (id, name, createdAt, updatedAt) VALUES ('uxpo_inst', 'Pasang UXPO', '${old}', '${old}')`);
await seed(`INSERT INTO admin_users (id, username, password, name, role, area_id, createdAt, updatedAt)
  VALUES ('uxpo_col', 'uxpo-col', 'x', 'Kolektor UXPO', 'COLLECTOR', 'uxpo_area', '${old}', '${old}')`);
// Name, status, area, installer, coordinates, expiry and created time differ, so every column is used.
const people = [
  ['satu', 'active', `'uxpo_area'`, `'uxpo_inst'`, '-6.2', '106.816666', `'2025-03-01 20:00:00'`, '2025-01-03 01:00:00'],
  ['dua', 'isolated', 'NULL', 'NULL', 'NULL', 'NULL', `'2025-04-05 03:00:00'`, '2025-01-02 18:30:00'],
  ['tiga', 'stop', `'uxpo_area'`, 'NULL', '0.5', '100', 'NULL', '2025-01-01 01:00:00'],
];
for (const [name, status, area, installer, lat, lon, expired, created] of people) {
  await seed(`INSERT INTO pppoe_users (id, username, password, name, phone, status, profileId, areaId, installer_id, latitude, longitude, expiredAt, customer_id, subscriptionType, postpaidIsolirMode, connectionType, createdAt, updatedAt)
    VALUES ('uxpo_${name}', 'uxpo-${name}', 'rahasia-${name}', 'Orang ${name}', '62839${name.length}', '${status}', 'uxpo_plan', ${area}, ${installer}, ${lat}, ${lon}, ${expired}, 'UX-${name}', 'PREPAID', 'DUE_DATE', 'PPPOE', '${created}', '${created}')`);
}
for (const [n, user, status, due] of [[1, 'satu', 'PENDING', '2031-01-10'], [2, 'dua', 'PENDING', '2025-01-10'], [3, 'tiga', 'PAID', '2025-02-10']]) {
  await seed(`INSERT INTO invoices (id, invoiceNumber, userId, amount, status, dueDate, createdAt, updatedAt)
    VALUES ('uxpo_i${n}', 'UXPO-${n}', 'uxpo_${user}', 100000, '${status}', '${due}', '${old}', '${old}')`);
}

// The files of a zip by name, from its central directory.
const unzip = (buffer) => {
  let end = buffer.length - 22;
  while (end >= 0 && buffer.readUInt32LE(end) !== 0x06054b50) end--;
  const files = {};
  let at = buffer.readUInt32LE(end + 16);
  for (let i = 0; i < buffer.readUInt16LE(end + 10); i++) {
    const [method, size, name, extra, comment, local] = [buffer.readUInt16LE(at + 10), buffer.readUInt32LE(at + 20), buffer.readUInt16LE(at + 28), buffer.readUInt16LE(at + 30), buffer.readUInt16LE(at + 32), buffer.readUInt32LE(at + 42)];
    const start = local + 30 + buffer.readUInt16LE(local + 26) + buffer.readUInt16LE(local + 28);
    const raw = buffer.subarray(start, start + size);
    files[buffer.toString('utf8', at + 46, at + 46 + name)] = (method === 8 ? inflateRawSync(raw) : raw).toString('utf8');
    at += 46 + name + extra + comment;
  }
  return files;
};
const plain = (xml) => xml.replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&quot;/g, '"').replace(/&apos;/g, "'").replace(/&amp;/g, '&');
const texts = (xml) => plain([...xml.matchAll(/<t(?: [^>]*)?>([^<]*)<\/t>/g)].map((m) => m[1]).join(''));
const sheet = (buffer) => {
  const files = unzip(buffer);
  const shared = [...(files['xl/sharedStrings.xml'] ?? '').matchAll(/<si>(.*?)<\/si>/gs)].map((m) => texts(m[1]));
  const cells = [...files['xl/worksheets/sheet1.xml'].matchAll(/<c r="([A-Z]+\d+)"([^>]*?)(?:\/>|>(.*?)<\/c>)/gs)]
    .map(([, ref, attributes, inner = '']) => {
      const value = inner.match(/<v>([^<]*)<\/v>/)?.[1];
      if (attributes.includes('t="s"')) return [ref, shared[Number(value)]];
      if (value === undefined) return [ref, texts(inner)];
      return [ref, attributes.includes('t="str"') ? plain(value) : Number(value)];
    })
    .filter(([, value]) => value !== '');
  return { name: files['xl/workbook.xml'].match(/<sheet [^>]*name="([^"]*)"/)?.[1], cells };
};

const get = async (base, query, actor) => {
  const token = actor ? fixtures.tokens.admin[actor] : null;
  const response = await fetch(`${base}/api/pppoe/users/export?${query}`, { headers: token ? { cookie: `next-auth.session-token=${token}` } : {} });
  const buffer = Buffer.from(await response.arrayBuffer());
  const head = { status: response.status, type: response.headers.get('content-type'), disposition: response.headers.get('content-disposition') };
  return response.ok ? { ...head, ...sheet(buffer) } : { status: response.status };
};
const both = async (label, query, actor = 'super') => {
  const [legacy, rust] = [await get('http://127.0.0.1:3101', query, actor), await get('http://127.0.0.1:3102', query, actor)];
  check(label, legacy, rust);
  return legacy;
};

for (const [label, query] of [['all of them', 'search=uxpo'], ['with passwords', 'search=uxpo&includePassword=true']]) {
  const legacy = await both(label, query);
  if (!legacy.cells?.some(([, value]) => value === 'uxpo-satu')) weak(`${label}: legacy answered ${legacy.status} without the customers`);
}
for (const actor of [null, 'viewer']) await both(`as ${actor}`, 'search=uxpo', actor);

const pdf = (query, note, rows) => ({ method: 'GET', path: `/api/pppoe/users/export?format=pdf&search=uxpo${query}`, actor: 'super', note, expect: { status: 200, 'pdfData.rows.length': rows }, ignore: ['generatedAt'] });
await scenario('the PDF table', [
  pdf('', 'all', 3),
  pdf('&status=active', 'one status', 1),
  pdf('&areaId=uxpo_area', 'one area', 2),
  pdf('&profileId=uxpo_plan&routerId=global', 'plan, no router', 3),
  pdf('&installerId=uxpo_inst', 'one installer', 1),
  pdf('&installerId=none', 'no installer', 2),
  pdf('&paymentStatus=unpaid', 'unpaid', 2),
  pdf('&paymentStatus=overdue', 'overdue', 1),
  pdf('&paymentStatus=paid', 'paid', 1),
  pdf('&paymentStatus=none', 'no bills', 0),
  pdf('&paymentStatus=isolated', 'isolated', 1),
  pdf('&dueFrom=2025-02-28&dueTo=2025-01-01', 'a reversed range', 2),
  pdf('&paymentStatus=paid&dueFrom=2025-02-01&dueTo=2025-02-28', 'paid in a range', 1),
  pdf('&collectorId=uxpo_col', 'a collector', 2),
  pdf('&collectorId=uxpo_none', 'an unknown collector', 0),
]);

await seed(`DELETE FROM invoices WHERE id LIKE 'uxpo%'`);
await seed(`DELETE FROM pppoe_users WHERE id LIKE 'uxpo%'`);
await seed(`DELETE FROM admin_users WHERE id = 'uxpo_col'`);
await seed(`DELETE FROM installers WHERE id = 'uxpo_inst'`);
await seed(`DELETE FROM pppoe_areas WHERE id = 'uxpo_area'`);
await seed(`DELETE FROM pppoe_profiles WHERE id = 'uxpo_plan'`);
await finish();
