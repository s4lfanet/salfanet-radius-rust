// Customer export, import template and import on both backends, each on its own copy of the database.
import { readFileSync } from 'node:fs';
import { inflateRawSync } from 'node:zlib';
import { check, finish, read, seed, weak } from './write-diff.mjs';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const old = '2025-02-01 03:00:00.000';
await seed(`INSERT INTO pppoe_customers (id, customerId, name, phone, idCardNumber, isActive, createdAt, updatedAt)
  VALUES ('cfil_1', 'CF000001', 'Berkas Satu', '628390099001', '3171234567890001', 1, '${old}', '${old}'),
         ('cfil_2', 'CF000002', 'Berkas Dua', '628390099002', NULL, 0, '2025-03-01 20:00:00.000', '${old}')`);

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

const bases = ['http://127.0.0.1:3101', 'http://127.0.0.1:3102'];
const cookie = (actor) => (actor ? { cookie: `next-auth.session-token=${fixtures.tokens.admin[actor]}` } : {});
const get = async (base, path, actor, address) => {
  const response = await fetch(base + path, { headers: { ...cookie(actor), 'x-forwarded-for': address, 'x-real-ip': address } });
  const buffer = Buffer.from(await response.arrayBuffer());
  const head = { status: response.status, type: response.headers.get('content-type'), disposition: response.headers.get('content-disposition') };
  if (!response.ok) return { status: response.status, body: buffer.toString() };
  if (head.type.startsWith('text/csv')) return { ...head, type: 'text/csv', body: buffer.toString() };
  const extra = ['x-export-page', 'x-export-limit', 'x-export-count'].map((name) => response.headers.get(name));
  return { ...head, extra, ...sheet(buffer) };
};
let caller = 0;
const both = async (label, path, actor = 'super') => {
  // A new caller address each time, so the export limit does not get in the way.
  const address = `198.51.100.${++caller}`;
  const [legacy, rust] = [await get(bases[0], path, actor, address), await get(bases[1], path, actor, address)];
  check(label, legacy, rust);
  return legacy;
};
const exported = await both('export', '/api/pppoe/customers/export');
if (!exported.cells?.some(([, value]) => value === 'Berkas Satu')) weak(`export: legacy answered ${exported.status} without the customers`);
await both('second page of one', '/api/pppoe/customers/export?page=2&limit=1');
await both('export signed out', '/api/pppoe/customers/export', null);
await both('csv template', '/api/pppoe/customers/bulk?type=template');
await both('xlsx template', '/api/pppoe/customers/bulk?type=template&format=xlsx');
await both('no template asked', '/api/pppoe/customers/bulk');

const upload = async (base, name, content, actor) => {
  const form = new FormData();
  if (name) form.append('file', new Blob([content]), name);
  else form.append('other', 'x');
  const response = await fetch(`${base}/api/pppoe/customers/bulk`, { method: 'POST', headers: cookie(actor), body: form });
  return { status: response.status, body: await response.json() };
};
const post = async (label, name, content, actor = 'super') => {
  const [legacy, rust] = [await upload(bases[0], name, content, actor), await upload(bases[1], name, content, actor)];
  // A row the database refuses carries Prisma's own text on the legacy side.
  const plain = ({ status, body }) => ({ status, body: body.results ? { ...body, results: { ...body.results,
    errors: body.results.errors.map((e) => (/prisma|tidak dapat disimpan/i.test(e.error) ? { ...e, error: 'database refused' } : e)) } } : body });
  check(label, plain(legacy), plain(rust));
  return legacy;
};
const csv = [
  'ID Pelanggan,Nama Lengkap *,No. HP *,Email,Alamat,No. KTP',
  'CF000009,Impor Satu,628390099011,a@example.com,"Jalan A, B",3171234567890002',
  'CF000001,Impor Dua,628390099012,,,',
  ',,628390099013,,,',
  ',Impor Empat,628390099001,,,',
  ',Impor Lima,628390099015,,,123',
  'CF000016,Impor Enam,628390099016,f@example.com,Jalan F,3171234567890006',
].join('\r\n');
const imported = await post('csv import', 'a.csv', csv);
if (imported.body.results?.success !== 2) weak(`csv import: legacy said ${JSON.stringify(imported.body)}`);
await post('no file', null, '');
await post('wrong kind', 'a.txt', 'x');
await post('only a header', 'a.csv', 'name,phone\n');
await post('missing column', 'a.csv', 'name,email\nx,y\n');
await post('not a workbook', 'a.xlsx', 'plain text');
await post('viewer', 'a.csv', csv, 'viewer');

// The export of one side, with new phone numbers taken out of the way, goes back in on both.
const file = Buffer.from(await (await fetch(`${bases[0]}/api/pppoe/customers/export`, { headers: { ...cookie('super'), 'x-forwarded-for': '198.51.100.200', 'x-real-ip': '198.51.100.200' } })).arrayBuffer());
await seed(`DELETE FROM pppoe_customers WHERE id = 'cfil_2'`);
await post('xlsx import of an export', 'export.xlsx', file);

const rows = await read(`SELECT name, phone, email, address, idCardNumber, CAST(isActive AS CHAR) AS active,
  CASE WHEN customerId LIKE 'CF%' THEN customerId ELSE 'made up' END AS number
  FROM pppoe_customers WHERE phone LIKE '628390099%' ORDER BY phone`);
check('customers saved', rows.legacy, rows.rust);

await seed(`DELETE FROM pppoe_customers WHERE phone LIKE '628390099%'`);
await finish();
