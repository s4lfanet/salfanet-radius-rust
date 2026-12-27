// GET /api/sessions/export on both backends, each on its own copy of the database. Compared: the PDF table as sent,
// and the sheet name, cells and headers of the Excel file (widths and styling are the writing library's own).
// The company is on UTC for the comparison. On another zone Rust differs on purpose (days are shown and filtered as
// stored, and `routerId` may be a router's ID); those are checked against Rust alone at the end.
import { readFileSync } from 'node:fs';
import { inflateRawSync } from 'node:zlib';
import { check, finish, scenario, seed, weak } from './write-diff.mjs';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));

await seed('CREATE TABLE xp_keep_company AS SELECT id, timezone, updatedAt FROM companies');
await seed(`UPDATE companies SET timezone = 'UTC'`);
await seed(`INSERT INTO nas (id, name, nasname, shortname, ipAddress, username, password, port, secret, authMode, isActive, createdAt, updatedAt)
  VALUES ('xp_nas', 'Router XP', '192.0.2.201', 'xp_nas', '192.0.2.201', 'x', 'x', 8728, 'x', 'radius', 0, '2025-01-01', '2025-01-01')`);
const acct = (n, user, nas, start, stop, seconds, up, down) => seed(`INSERT INTO radacct (acctsessionid, acctuniqueid, username, nasipaddress, acctstarttime, acctstoptime, acctsessiontime,
    acctinputoctets, acctoutputoctets, calledstationid, callingstationid, acctterminatecause, framedipaddress)
  VALUES ('xp-${n}', 'xp-uniq-${n}', '${user}', '${nas}', '${start}', ${stop ? `'${stop}'` : 'NULL'}, ${seconds ?? 'NULL'}, ${up}, ${down}, '', 'AA:0${n}', '${stop ? 'User-Request' : ''}', '10.7.0.${n}')`);
await acct(1, 'xpt-satu', '192.0.2.201', '2025-03-10 08:00:00', '2025-03-10 09:00:00', 3600, 1152, 5368709120);
await acct(2, 'xpt-dua', '192.0.2.201', '2025-03-10 18:30:00', '2025-03-11 01:00:00', 90000, 1024, 0); // the next day when moved to Jakarta
await acct(3, 'xpt-tiga', '198.51.100.9', '2025-03-11 16:00:00', null, 61, 1536, 10240);
await acct(4, 'xpt-empat', '192.0.2.201', '2025-03-12 00:00:00', null, null, 0, 0);
await acct(5, 'xpt_lima', '192.0.2.201', '2025-03-09 23:59:59', '2025-03-10 00:00:00', 59, 1, 2);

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
  const response = await fetch(`${base}/api/sessions/export?${query}`, { headers: token ? { cookie: `next-auth.session-token=${token}` } : {} });
  const buffer = Buffer.from(await response.arrayBuffer());
  const head = { status: response.status, type: response.headers.get('content-type'), disposition: response.headers.get('content-disposition') };
  return response.ok ? { ...head, ...sheet(buffer) } : { status: response.status };
};

const files = [
  ['active', 'mode=active&username=xpt'],
  ['history', 'username=xpt'],
  ['history between days', 'mode=history&username=xpt&startDate=2025-03-10&endDate=2025-03-11'],
  ['one router address', 'username=xp&routerId=192.0.2.201'],
  ['nothing', 'format=excel&username=xp-nobody'],
];
for (const [label, query] of files) {
  const [legacy, rust] = [await get('http://127.0.0.1:3101', query, 'super'), await get('http://127.0.0.1:3102', query, 'super')];
  check(label, legacy, rust);
  if (legacy.status !== 200 || !legacy.cells?.length) weak(`${label}: legacy answered ${legacy.status} without cells`);
}
for (const actor of [null, 'viewer']) {
  check(`refused for ${actor}`, (await get('http://127.0.0.1:3101', 'mode=active', actor)).status, (await get('http://127.0.0.1:3102', 'mode=active', actor)).status);
}

const pdf = (query, note, expect) => ({ method: 'GET', path: `/api/sessions/export?format=pdf&${query}`, actor: 'super', note, expect, ignore: ['generatedAt'] });
await scenario('the PDF table', [
  pdf('mode=active&username=xpt', 'active', { status: 200, 'pdfData.rows.length': 2 }),
  pdf('username=xpt', 'history', { status: 200, 'pdfData.rows.length': 5 }),
  pdf('username=xp-nobody', 'nothing', { status: 200, 'pdfData.rows.length': 0 }),
  { method: 'GET', path: '/api/sessions/export?username=xpt&startDate=soon&endDate=later', actor: 'super', note: 'dates that are not dates', expect: { status: 500 } },
]);

await seed(`UPDATE companies SET timezone = 'Asia/Jakarta'`);
const rows = async (query) => {
  const response = await fetch(`http://127.0.0.1:3102/api/sessions/export?format=pdf&username=xpt&${query}`, {
    headers: { cookie: `next-auth.session-token=${fixtures.tokens.admin.super}` },
  });
  // Username and, in history, the start day.
  return (await response.json()).pdfData?.rows.map((row) => `${row[1]} ${row[3]}`);
};
check('a late session keeps its day', ['xpt-dua 10/03/2025', 'xpt-satu 10/03/2025'], (await rows('startDate=2025-03-10&endDate=2025-03-10'))?.sort());
const byId = await rows('routerId=xp_nas');
check('a router ID finds its sessions', ['xpt-dua', 'xpt-empat', 'xpt-satu', 'xpt_lima'], byId?.map((row) => row.split(' ')[0]).sort());
check('the same by address', byId, await rows('routerId=192.0.2.201'));

await seed(`DELETE FROM radacct WHERE acctsessionid LIKE 'xp-%'`);
await seed(`DELETE FROM nas WHERE id = 'xp_nas'`);
await seed('UPDATE companies c JOIN xp_keep_company k ON k.id = c.id SET c.timezone = k.timezone, c.updatedAt = k.updatedAt');
await seed('DROP TABLE xp_keep_company');
await finish();
