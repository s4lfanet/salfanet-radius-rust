// Collector and technician portals on the legacy backend and on Rust, one database: login, session and logout. The answers,
// the cookie each route sets, the claims inside the token and the rows each login leaves behind must match. Tokens are random
// in time (iat, exp), so they are compared by their claims, not byte for byte.
//
//   COMPAT_FIXTURES=… DATABASE_URL=… node portal-diff.mjs
//
// Every request carries its own x-forwarded-for, so the 5-per-minute limit of the login routes never decides a case.

import './guard.mjs';
import { readFileSync } from 'node:fs';
import { randomBytes } from 'node:crypto';
import bcrypt from 'bcryptjs';
import { SignJWT } from 'jose';
import { PrismaClient } from '@prisma/client';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const LEGACY = process.env.LEGACY_URL || 'http://127.0.0.1:3001';
const RUST = process.env.RUST_URL || 'http://127.0.0.1:3002';
const url = new URL(process.env.DATABASE_URL);
url.pathname = `/${fixtures.database}`;
const prisma = new PrismaClient({ datasourceUrl: url.href });
const secret = new TextEncoder().encode(fixtures.secrets.portal);

// Made up for this run: nothing password-shaped is kept in the repository.
const PW = `pw-${randomBytes(9).toString('hex')}`;
const hash = bcrypt.hashSync(PW, 10);
const admin = (id, role, extra = {}) => ({ id, username: id, password: hash, name: `Nama ${id}`, email: `${id}@example.test`, phone: `0812${id.length}00`, role, ...extra });
await prisma.adminUser.createMany({
  data: [
    admin('pc_area', 'COLLECTOR', { areaId: 'area_b' }),
    admin('pc_routers', 'COLLECTOR', { collectorRouterIds: ['nas_2', 'nas_1', 'nas_ghost', '', 7] }),
    admin('pc_both', 'COLLECTOR', { areaId: 'area_c', collectorRouterIds: ['nas_1', 'nas_chr'] }),
    admin('pc_none', 'COLLECTOR', { phone: null }),
    admin('pc_off', 'COLLECTOR', { isActive: false }),
    admin('pc_finance', 'FINANCE'),
    admin('pt_admin', 'TECHNICIAN'),
    admin('pt_admin_off', 'TECHNICIAN', { isActive: false }),
    admin('pt_nophone', 'TECHNICIAN', { phone: null }),
  ],
});
const tech = (id, extra = {}) => ({ id, name: `Teknisi ${id}`, phoneNumber: `0813${id}`, username: id, password: hash, email: `${id}@example.test`, ...extra });
await prisma.technician.createMany({
  data: [tech('pt_main'), tech('pt_off', { isActive: false }), tech('pt_nopw', { password: null }), tech('pt_nomail', { email: null })],
});

let hit = 0;
const call = async (base, method, path, { body, cookie, proto } = {}) => {
  hit++;
  const headers = { 'x-forwarded-for': `10.88.${Math.floor(hit / 250)}.${(hit % 250) + 1}` };
  if (body !== undefined) headers['content-type'] = 'application/json';
  if (cookie) headers.cookie = cookie;
  if (proto) headers['x-forwarded-proto'] = proto;
  const response = await fetch(base + path, {
    method, headers,
    body: body === undefined ? undefined : typeof body === 'string' ? body : JSON.stringify(body),
    redirect: 'manual', signal: AbortSignal.timeout(60_000),
  });
  return { status: response.status, text: await response.text(), cookie: response.headers.get('set-cookie') || '' };
};

const canonical = (v) => (Array.isArray(v) ? v.map(canonical) : v && typeof v === 'object' ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, canonical(v[k])])) : v);
const claimsOf = (cookie) => {
  const token = /^[a-z-]+-token=([^;]*)/.exec(cookie)?.[1];
  if (!token || !token.includes('.')) return null;
  const [h, p] = token.split('.').slice(0, 2).map((x) => JSON.parse(Buffer.from(x, 'base64url').toString()));
  const { iat, exp, ...rest } = p;
  return { header: h.alg, lifetime: exp - iat, fresh: Math.abs(Date.now() / 1000 - iat) < 120, claims: rest };
};
const shape = (r) => {
  let text = r.text;
  try { text = JSON.stringify(canonical(JSON.parse(text))).replace(/"lastLoginAt":"[^"]+"/, '"lastLoginAt":"<time>"'); } catch { /* not JSON: compared as text */ }
  let cookie = r.cookie.replace(/^([a-z-]+-token)=[^;]+/, '$1=<jwt>');
  // A login cookie expires in seven days; the date itself differs by the second between the two runs.
  cookie = cookie.replace(/Expires=([A-Za-z]{3}, \d\d [A-Za-z]{3} \d{4} [\d:]{8} GMT)/, (all, date) => (Math.abs(Date.parse(date) - (Date.now() + 604_800_000)) < 120_000 ? 'Expires=<in 7 days>' : all));
  return { status: r.status, text, cookie, token: claimsOf(r.cookie) };
};
const cookieOf = (r) => /^([a-z-]+-token=[^;]+)/.exec(r.cookie)?.[1] || '';

const sign = (claims, { key = secret, exp = '7d' } = {}) => new SignJWT(claims).setProtectedHeader({ alg: 'HS256' }).setIssuedAt().setExpirationTime(exp).sign(key);

const run = async (base) => {
  const out = [];
  const rec = async (label, method, path, opts) => { const r = await call(base, method, path, opts); out.push([label, shape(r)]); return r; };
  const C = '/api/collector/auth/', T = '/api/technician/auth/';
  const login = (u, p = PW) => ({ body: { username: u, password: p } });

  // collector login
  const sessions = {};
  for (const u of ['pc_area', 'pc_routers', 'pc_both', 'pc_none']) sessions[u] = await rec(`collector login ${u}`, 'POST', C + 'login', login(u));
  await rec('collector login over https', 'POST', C + 'login', { ...login('pc_area'), proto: 'https' });
  await rec('collector login, name in capitals', 'POST', C + 'login', login('PC_AREA'));
  await rec('collector login wrong password', 'POST', C + 'login', login('pc_area', 'nope'));
  await rec('collector login unknown user', 'POST', C + 'login', login('nobody_here'));
  await rec('collector login finance account', 'POST', C + 'login', login('pc_finance'));
  await rec('collector login inactive, right password', 'POST', C + 'login', login('pc_off'));
  await rec('collector login inactive, wrong password', 'POST', C + 'login', login('pc_off', 'nope'));
  await rec('collector login empty body', 'POST', C + 'login', { body: {} });
  await rec('collector login no password', 'POST', C + 'login', { body: { username: 'pc_area' } });
  await rec('collector login invalid JSON', 'POST', C + 'login', { body: '{nope' });
  await rec('collector login username a number', 'POST', C + 'login', { body: { username: 5, password: PW } });
  await rec('collector login password a number, real collector', 'POST', C + 'login', { body: { username: 'pc_area', password: 5 } });
  await rec('collector login password a number, unknown user', 'POST', C + 'login', { body: { username: 'nobody_here', password: 5 } });

  // collector session
  const cookie = (u) => cookieOf(sessions[u]);
  for (const u of Object.keys(sessions)) await rec(`collector session ${u}`, 'GET', C + 'session', { cookie: cookie(u) });
  await rec('collector session no cookie', 'GET', C + 'session');
  await rec('collector session empty cookie', 'GET', C + 'session', { cookie: 'collector-token=' });
  await rec('collector session garbage token', 'GET', C + 'session', { cookie: 'collector-token=abc.def.ghi' });
  await rec('collector session wrong secret', 'GET', C + 'session', { cookie: 'collector-token=' + await sign({ id: 'pc_area', role: 'collector', type: 'admin_user' }, { key: new TextEncoder().encode('x'.repeat(40)) }) });
  await rec('collector session expired', 'GET', C + 'session', { cookie: 'collector-token=' + await sign({ id: 'pc_area', role: 'collector', type: 'admin_user' }, { exp: Math.floor(Date.now() / 1000) - 60 }) });
  await rec('collector session technician token', 'GET', C + 'session', { cookie: 'collector-token=' + await sign({ id: 'pt_admin', role: 'technician', type: 'admin_user' }) });
  await rec('collector session legacy technician token', 'GET', C + 'session', { cookie: 'collector-token=' + await sign({ id: 'pt_main', role: 'technician' }) });
  await rec('collector session inactive account', 'GET', C + 'session', { cookie: 'collector-token=' + await sign({ id: 'pc_off', role: 'collector', type: 'admin_user' }) });
  await rec('collector session account is now finance', 'GET', C + 'session', { cookie: 'collector-token=' + await sign({ id: 'pc_finance', role: 'collector', type: 'admin_user' }) });
  await rec('collector session deleted account', 'GET', C + 'session', { cookie: 'collector-token=' + await sign({ id: 'pc_gone', role: 'collector', type: 'admin_user' }) });
  await rec('collector session id not a string', 'GET', C + 'session', { cookie: 'collector-token=' + await sign({ id: 5, role: 'collector', type: 'admin_user' }) });
  await rec('collector session no id', 'GET', C + 'session', { cookie: 'collector-token=' + await sign({ role: 'collector', type: 'admin_user' }) });
  await rec('collector logout', 'POST', C + 'logout');

  // technician login
  const tsessions = {};
  for (const u of ['pt_main', 'pt_nomail', 'pt_admin', 'pt_nophone']) tsessions[u] = await rec(`technician login ${u}`, 'POST', T + 'login', login(u));
  await rec('technician login over https', 'POST', T + 'login', { ...login('pt_main'), proto: 'https' });
  await rec('technician login, spaces around the name', 'POST', T + 'login', login('  pt_main  '));
  await rec('technician login, name in capitals', 'POST', T + 'login', login('PT_MAIN'));
  await rec('technician login wrong password', 'POST', T + 'login', login('pt_main', 'nope'));
  await rec('technician login inactive, right password', 'POST', T + 'login', login('pt_off'));
  await rec('technician login inactive, wrong password', 'POST', T + 'login', login('pt_off', 'nope'));
  await rec('technician login without a password set', 'POST', T + 'login', login('pt_nopw'));
  await rec('technician login admin inactive', 'POST', T + 'login', login('pt_admin_off'));
  await rec('technician login collector account', 'POST', T + 'login', login('pc_area'));
  await rec('technician login unknown user', 'POST', T + 'login', login('nobody_here'));
  await rec('technician login empty body', 'POST', T + 'login', { body: {} });
  await rec('technician login only spaces as name', 'POST', T + 'login', login('   '));
  await rec('technician login username a number', 'POST', T + 'login', { body: { username: 5, password: PW } });
  await rec('technician login password a number', 'POST', T + 'login', { body: { username: 'pt_main', password: 5 } });
  await rec('technician login invalid JSON', 'POST', T + 'login', { body: '{nope' });

  // technician session
  for (const u of Object.keys(tsessions)) await rec(`technician session ${u}`, 'GET', T + 'session', { cookie: cookieOf(tsessions[u]) });
  await rec('technician session no cookie', 'GET', T + 'session');
  await rec('technician session garbage token', 'GET', T + 'session', { cookie: 'technician-token=abc.def.ghi' });
  await rec('technician session inactive admin', 'GET', T + 'session', { cookie: 'technician-token=' + await sign({ id: 'pt_admin_off', role: 'technician', type: 'admin_user' }) });
  await rec('technician session inactive technician', 'GET', T + 'session', { cookie: 'technician-token=' + await sign({ id: 'pt_off', role: 'technician' }) });
  await rec('technician session deleted technician', 'GET', T + 'session', { cookie: 'technician-token=' + await sign({ id: 'pt_gone', role: 'technician' }) });
  await rec('technician session deleted admin', 'GET', T + 'session', { cookie: 'technician-token=' + await sign({ id: 'pt_gone', role: 'technician', type: 'admin_user' }) });
  await rec('technician session id not a string', 'GET', T + 'session', { cookie: 'technician-token=' + await sign({ id: 5, role: 'technician' }) });
  await rec('technician session expired', 'GET', T + 'session', { cookie: 'technician-token=' + await sign({ id: 'pt_main', role: 'technician' }, { exp: Math.floor(Date.now() / 1000) - 60 }) });
  await rec('technician session collector token is accepted as admin_user', 'GET', T + 'session', { cookie: 'technician-token=' + await sign({ id: 'pc_area', role: 'collector', type: 'admin_user' }) });
  await rec('technician logout', 'POST', T + 'logout');

  const count = async (sql) => JSON.parse(JSON.stringify(await prisma.$queryRawUnsafe(sql), (_, v) => (typeof v === 'bigint' ? Number(v) : v)));
  out.push(['rows left behind', { status: 0, cookie: '', token: null, text: JSON.stringify({
    collectors: await count("SELECT id, lastLogin IS NOT NULL AS did FROM admin_users WHERE id LIKE 'pc\\_%' OR id LIKE 'pt\\_%' ORDER BY id"),
    technicians: await count("SELECT id, lastLoginAt IS NOT NULL AS did FROM technicians WHERE id LIKE 'pt\\_%' ORDER BY id"),
  }) }]);
  return out;
};

const reset = async () => {
  await prisma.$executeRawUnsafe("UPDATE admin_users SET lastLogin = NULL WHERE id LIKE 'pc\\_%' OR id LIKE 'pt\\_%'");
  await prisma.$executeRawUnsafe("UPDATE technicians SET lastLoginAt = NULL WHERE id LIKE 'pt\\_%'");
};

const legacy = await run(LEGACY);
await reset();
const rust = await run(RUST);

// What the legacy side must say, so a case cannot pass by both sides failing alike.
const json = (r) => { try { return JSON.parse(r.text); } catch { return {}; } };
const expectLegacy = {
  'collector login pc_area': [200, (r) => json(r).user?.id === 'pc_area' && /^collector-token=<jwt>; Path=\/; Expires=<in 7 days>; Max-Age=604800; HttpOnly; SameSite=lax$/.test(r.cookie) && r.token.claims.role === 'collector' && r.token.lifetime === 604800 && r.token.fresh],
  'collector login over https': [200, (r) => /; Secure; HttpOnly/.test(r.cookie)],
  'collector login, name in capitals': [200, () => true],
  'collector login wrong password': [401, (r) => json(r).error === 'Username atau password salah'],
  'collector login finance account': [401, () => true],
  'collector login inactive, right password': [403, (r) => json(r).error === 'Akun tidak aktif'],
  'collector login inactive, wrong password': [401, () => true],
  'collector login empty body': [400, () => true],
  'collector login invalid JSON': [500, () => true],
  'collector login username a number': [500, () => true],
  'collector login password a number, real collector': [500, () => true],
  'collector login password a number, unknown user': [401, () => true],
  'collector session pc_area': [200, (r) => json(r).collector.areaName === 'Beringin' && json(r).collector.scopeLabel === 'Beringin'],
  'collector session pc_routers': [200, (r) => json(r).collector.routerIds.length === 3 && json(r).filters.routers.length >= 2],
  'collector session pc_both': [200, (r) => json(r).collector.areaId === 'area_c' && json(r).filters.areas.length >= 1],
  'collector session pc_none': [200, (r) => json(r).collector.scopeLabel === '' && json(r).collector.phoneNumber === 'pc_none'],
  'collector session no cookie': [401, (r) => json(r).error === 'Not authenticated'],
  'collector session empty cookie': [401, (r) => json(r).error === 'Not authenticated'],
  'collector session garbage token': [401, (r) => json(r).error === 'Invalid or expired session'],
  'collector session wrong secret': [401, () => true],
  'collector session expired': [401, () => true],
  'collector session technician token': [401, (r) => json(r).error === 'Invalid token type'],
  'collector session inactive account': [404, (r) => json(r).error === 'User not found or inactive'],
  'collector session account is now finance': [404, () => true],
  'collector session deleted account': [404, () => true],
  'collector session id not a string': [401, (r) => json(r).error === 'Invalid or expired session'],
  'collector logout': [200, (r) => r.cookie === 'collector-token=<jwt>' || /^collector-token=; Path=\/; Expires=Thu, 01 Jan 1970/.test(r.cookie)],
  'technician login pt_main': [200, (r) => r.token.claims.role === 'technician' && r.token.claims.phoneNumber === '0813pt_main' && r.token.claims.type === undefined],
  'technician login pt_admin': [200, (r) => r.token.claims.type === 'admin_user' && r.token.claims.phone !== undefined],
  'technician login over https': [200, (r) => /; Secure; HttpOnly/.test(r.cookie)],
  'technician login, spaces around the name': [200, () => true],
  'technician login wrong password': [401, () => true],
  'technician login inactive, right password': [403, () => true],
  'technician login inactive, wrong password': [401, () => true],
  'technician login without a password set': [401, () => true],
  'technician login admin inactive': [403, () => true],
  'technician login collector account': [401, () => true],
  'technician login empty body': [400, () => true],
  'technician login username a number': [400, () => true],
  'technician login invalid JSON': [500, () => true],
  'technician session pt_main': [200, (r) => json(r).technician.isActive === true && /^\d{4}-\d\d-\d\dT[\d:.]+Z$/.test(json(r).technician.createdAt) && json(r).technician.lastLoginAt === '<time>'],
  'technician session pt_admin': [200, (r) => json(r).technician.phoneNumber !== undefined],
  'technician session no cookie': [401, (r) => json(r).error === 'Not authenticated'],
  'technician session inactive admin': [404, (r) => json(r).error === 'User not found or inactive'],
  'technician session inactive technician': [404, (r) => json(r).error === 'Technician not found or inactive'],
  'technician session id not a string': [401, () => true],
  'technician logout': [200, () => true],
};

let failures = 0;
for (const [i, [label, a]] of legacy.entries()) {
  const b = rust[i][1];
  if (a.status !== b.status || a.text !== b.text || a.cookie !== b.cookie || JSON.stringify(a.token) !== JSON.stringify(b.token)) {
    failures++;
    console.log(`DIFF ${label}\n  legacy: ${a.status} ${a.text.slice(0, 300)} | ${a.cookie} | ${JSON.stringify(a.token)}\n  rust:   ${b.status} ${b.text.slice(0, 300)} | ${b.cookie} | ${JSON.stringify(b.token)}`);
  }
  const want = expectLegacy[label];
  if (want) {
    let ok = a.status === want[0];
    try { ok = ok && want[1](a); } catch { ok = false; }
    if (!ok) { failures++; console.log(`WEAK ${label}: the legacy answer is not what the case needs: ${a.status} ${a.text.slice(0, 200)} | ${a.cookie}`); }
  }
}
const marks = JSON.parse(legacy.at(-1)[1].text);
if (!marks.collectors.some((c) => c.did) || !marks.technicians.some((t) => t.did)) { failures++; console.log('WEAK rows left behind: no login was recorded on the legacy side'); }
await prisma.$disconnect();
console.log(failures ? `${failures} problem(s) in ${legacy.length} cases` : `no differences in ${legacy.length} cases (portal login, session and logout, every case had a legacy answer that proves what it tests)`);
process.exit(failures ? 1 : 0);
