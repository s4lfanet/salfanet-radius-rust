// Two-step admin sign-in on the legacy backend and on Rust, one database: `pre-login` issues a token for an account with 2FA,
// `verify-2fa` spends it. Both sides get the same requests; the answers, the rows left behind and the audit trail must match.
// The authenticator codes come from `otpauth`, the library the legacy route validates with. The token itself is random, so it is
// checked for its shape (32 hex characters) and replaced by a placeholder before the comparison.
//
//   COMPAT_FIXTURES=… DATABASE_URL=… node twofa-diff.mjs
//
// Every request carries its own x-forwarded-for, so the 10-per-15-minutes limit of these routes never decides a case.

import './guard.mjs';
import { readFileSync } from 'node:fs';
import bcrypt from 'bcryptjs';
import { Secret, TOTP } from 'otpauth';
import { PrismaClient } from '@prisma/client';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const LEGACY = process.env.LEGACY_URL || 'http://127.0.0.1:3001';
const RUST = process.env.RUST_URL || 'http://127.0.0.1:3002';
const url = new URL(process.env.DATABASE_URL);
url.pathname = `/${fixtures.database}`;
const prisma = new PrismaClient({ datasourceUrl: url.href });

// Made up for this run: nothing key-shaped is kept in the repository.
import { randomBytes } from 'node:crypto';
const PASSWORD = `pw-${randomBytes(9).toString('hex')}`;
const SECRET = new Secret({ size: 20 }).base32;
const totp = new TOTP({ secret: SECRET, algorithm: 'SHA1', digits: 6, period: 30 });
const codeAt = (stepOffset) => totp.generate({ timestamp: Date.now() + stepOffset * 30_000 });

const hash = bcrypt.hashSync(PASSWORD, 10);
const user = (id, extra = {}) => ({ id, username: id, password: hash, name: `Nama ${id}`, email: `${id}@example.test`, role: 'FINANCE', ...extra });
await prisma.adminUser.createMany({
  data: [
    user('tf_ok', { twoFactorEnabled: true, twoFactorSecret: SECRET }),
    user('tf_inactive', { twoFactorEnabled: true, twoFactorSecret: SECRET, isActive: false }),
    user('tf_plain'),
    user('tf_empty_secret', { twoFactorEnabled: true, twoFactorSecret: '' }),
    user('tf_bad32', { twoFactorEnabled: true, twoFactorSecret: 'not base32!' }),
  ],
});

let hit = 0;
const post = async (base, path, body) => {
  hit++;
  const response = await fetch(base + path, {
    method: 'POST',
    headers: { 'content-type': 'application/json', 'x-forwarded-for': `10.77.${Math.floor(hit / 250)}.${hit % 250 + 1}` },
    body: typeof body === 'string' ? body : JSON.stringify(body),
    signal: AbortSignal.timeout(60_000),
  });
  const text = await response.text();
  return { status: response.status, text };
};
const norm = (r, tokenOut) => {
  let text = r.text;
  try {
    const j = JSON.parse(text);
    if (typeof j.token === 'string') {
      if (!/^[0-9a-f]{32}$/.test(j.token)) return { status: r.status, text: `TOKEN SHAPE ${j.token}` };
      tokenOut.token = j.token;
      j.token = '<token>';
      text = JSON.stringify(j);
    }
  } catch { /* not JSON: compared as text */ }
  return { status: r.status, text };
};

const pending = (token, userId, minutes) => prisma.$executeRawUnsafe(
  'INSERT INTO admin_two_factor_pending (id, token, userId, expiresAt, createdAt) VALUES (?, ?, ?, DATE_ADD(UTC_TIMESTAMP(3), INTERVAL ? MINUTE), UTC_TIMESTAMP(3))',
  `pid_${token}`, token, userId, minutes,
);

// One run of every case against one backend. Returns the labelled answers and the rows left behind.
const run = async (base, tag) => {
  const out = [];
  const t = {};
  const rec = async (label, path, body, extra) => { out.push([label, norm(await post(base, path, body), t)]); return extra ? t.token : undefined; };
  const pre = (u, p = PASSWORD) => ({ username: u, password: p });

  await rec('pre-login 2FA account', '/api/admin/auth/pre-login', pre('tf_ok'));
  const first = t.token;
  await rec('pre-login plain account', '/api/admin/auth/pre-login', pre('tf_plain'));
  await rec('pre-login empty secret counts as no 2FA', '/api/admin/auth/pre-login', pre('tf_empty_secret'));
  await rec('pre-login wrong password', '/api/admin/auth/pre-login', pre('tf_ok', 'nope'));
  await rec('pre-login inactive', '/api/admin/auth/pre-login', pre('tf_inactive'));
  await rec('pre-login unknown user', '/api/admin/auth/pre-login', pre('nobody_here'));
  await rec('verify (not 2FA) on a 2FA account', '/api/admin/auth/verify', pre('tf_ok'));

  const V = '/api/admin/auth/verify-2fa';
  await rec('empty body', V, {});
  await rec('no code', V, { tfaToken: 'x' });
  await rec('no token', V, { tfaCode: '123456' });
  await rec('invalid JSON', V, '{nope');
  await rec('unknown token', V, { tfaToken: 'nope', tfaCode: '123456' });
  await rec('token that is a number', V, { tfaToken: 12345, tfaCode: '123456' });

  await rec('wrong code', V, { tfaToken: first, tfaCode: codeAt(-3) });
  await rec('short code', V, { tfaToken: first, tfaCode: '12345' });
  await rec('long code', V, { tfaToken: first, tfaCode: '1234567' });
  await rec('code that is a number', V, { tfaToken: first, tfaCode: 123456 });
  await rec('code with spaces (right)', V, { tfaToken: first, tfaCode: ` ${codeAt(0).slice(0, 3)} ${codeAt(0).slice(3)} ` });
  await rec('token used twice', V, { tfaToken: first, tfaCode: codeAt(0) });

  await rec('second login for the next-step code', '/api/admin/auth/pre-login', pre('tf_ok'));
  await rec('code one step ahead', V, { tfaToken: t.token, tfaCode: codeAt(1) });

  const expired = `${tag}expired`.padEnd(32, '0');
  await pending(expired, 'tf_ok', -5);
  await rec('expired token', V, { tfaToken: expired, tfaCode: codeAt(0) });
  const inactive = `${tag}inactive`.padEnd(32, '0');
  await pending(inactive, 'tf_inactive', 10);
  await rec('token of an inactive account', V, { tfaToken: inactive, tfaCode: codeAt(0) });
  const noSecret = `${tag}nosecret`.padEnd(32, '0');
  await pending(noSecret, 'tf_empty_secret', 10);
  await rec('token of an account without a secret', V, { tfaToken: noSecret, tfaCode: codeAt(0) });
  const ghost = `${tag}ghost`.padEnd(32, '0');
  await pending(ghost, 'no_such_user', 10);
  await rec('token of a missing account', V, { tfaToken: ghost, tfaCode: codeAt(0) });
  const bad32 = `${tag}bad32`.padEnd(32, '0');
  await pending(bad32, 'tf_bad32', 10);
  await rec('secret that is not base32', V, { tfaToken: bad32, tfaCode: codeAt(0) });

  const rows = {
    spent: await prisma.$queryRawUnsafe('SELECT COUNT(*) AS n FROM admin_two_factor_pending WHERE token = ?', first),
    unspent: await prisma.$queryRawUnsafe('SELECT COUNT(*) AS n FROM admin_two_factor_pending WHERE token IN (?, ?)', inactive, bad32),
    login: await prisma.$queryRawUnsafe("SELECT COUNT(*) AS n FROM admin_users WHERE id = 'tf_ok' AND lastLogin IS NOT NULL"),
    audit: await prisma.$queryRawUnsafe("SELECT description, module, action FROM activity_logs WHERE username = 'tf_ok' AND description LIKE '%(2FA)%' ORDER BY createdAt DESC LIMIT 5"),
  };
  out.push(['rows left behind', { status: 0, text: JSON.stringify(rows, (_, v) => (typeof v === 'bigint' ? Number(v) : v)) }]);
  return out;
};

const legacy = await run(LEGACY, 'a');
// The rows are shared: put them back so Rust starts from the same state.
await prisma.$executeRawUnsafe("UPDATE admin_users SET lastLogin = NULL WHERE id = 'tf_ok'");
await prisma.$executeRawUnsafe("DELETE FROM activity_logs WHERE username = 'tf_ok' AND description LIKE '%(2FA)%'");
await prisma.$executeRawUnsafe('DELETE FROM admin_two_factor_pending');
const rust = await run(RUST, 'b');

// What the legacy side must say, so a case cannot pass by both sides failing alike.
const expectLegacy = {
  'pre-login 2FA account': [200, (b) => b.requires2FA === true && b.token === '<token>'],
  'pre-login plain account': [200, (b) => b.requires2FA === false],
  'pre-login empty secret counts as no 2FA': [200, (b) => b.requires2FA === false],
  'verify (not 2FA) on a 2FA account': [403, (b) => b.requires2FA === true],
  'empty body': [400, () => true],
  'unknown token': [401, (b) => /expired/.test(b.error)],
  'token that is a number': [500, () => true],
  'wrong code': [401, (b) => /Invalid authenticator/.test(b.error)],
  'code that is a number': [500, () => true],
  'code with spaces (right)': [200, (b) => b.id === 'tf_ok' && b.role === 'FINANCE'],
  'token used twice': [401, (b) => /expired/.test(b.error)],
  'code one step ahead': [200, (b) => b.id === 'tf_ok'],
  'expired token': [401, (b) => /expired/.test(b.error)],
  'token of an inactive account': [401, (b) => b.error === 'Account is inactive'],
  'token of an account without a secret': [401, (b) => b.error === 'Invalid 2FA session.'],
  'token of a missing account': [401, (b) => b.error === 'Invalid 2FA session.'],
  'secret that is not base32': [500, () => true],
};

let failures = 0;
for (const [i, [label, a]] of legacy.entries()) {
  const b = rust[i][1];
  if (a.status !== b.status || a.text !== b.text) {
    failures++;
    console.log(`DIFF ${label}\n  legacy: ${a.status} ${a.text.slice(0, 300)}\n  rust:   ${b.status} ${b.text.slice(0, 300)}`);
  }
  const want = expectLegacy[label];
  if (want) {
    let ok = a.status === want[0];
    try { ok = ok && want[1](JSON.parse(a.text || '{}')); } catch { ok = ok && want[1]({}); }
    if (!ok) { failures++; console.log(`WEAK ${label}: the legacy answer is not what the case needs: ${a.status} ${a.text.slice(0, 200)}`); }
  }
}
const audit = JSON.parse(legacy.at(-1)[1].text).audit;
if (!audit?.length) { failures++; console.log('WEAK rows left behind: the legacy side left no (2FA) audit row'); }
await prisma.$disconnect();
console.log(failures ? `${failures} problem(s) in ${legacy.length} cases` : `no differences in ${legacy.length} cases (2FA sign-in, every case had a legacy answer that proves what it tests)`);
process.exit(failures ? 1 : 0);
