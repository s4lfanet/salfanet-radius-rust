// Sets the company's time zone in the database named in the fixtures, before it is cloned and the servers start, so
// that both read it from the beginning.
//
//   DATABASE_URL=… COMPAT_FIXTURES=path.json node set-zone.mjs Asia/Jayapura

import './guard.mjs';
import { readFileSync } from 'node:fs';
import { PrismaClient } from '@prisma/client';

const fixtures = JSON.parse(readFileSync(process.env.COMPAT_FIXTURES, 'utf8'));
const zone = process.argv[2] ?? '';
if (!/^[A-Za-z_]+\/[A-Za-z_]+$/.test(zone)) throw new Error('usage: node set-zone.mjs Area/City');
const url = new URL(process.env.DATABASE_URL);
url.pathname = `/${fixtures.database}`;
const prisma = new PrismaClient({ datasourceUrl: url.href });
const changed = await prisma.$executeRawUnsafe(`UPDATE companies SET timezone = '${zone}'`);
const rows = await prisma.$queryRawUnsafe('SELECT COUNT(*) AS n FROM companies WHERE timezone = ?', zone);
await prisma.$disconnect();
if (!Number(rows[0].n)) throw new Error('there is no company row to set the zone on');
console.log(`company time zone is ${zone} (${changed} row changed)`);
