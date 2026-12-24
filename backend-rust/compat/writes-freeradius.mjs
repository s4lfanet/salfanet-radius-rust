// The FreeRADIUS service routes on both backends, with stand-ins for systemctl, pgrep, ps and freeradius, each backend
// on its own copy of the database. Compared: the answers, the service commands and radacct after the cleanup.
import { readFileSync } from 'node:fs';
import { check, compareTables, finish, mask, scenario, seed, weak } from './write-diff.mjs';

// Both count from the same start time; the requests are a moment apart.
mask(/\d+h \d{2}m \d{2}s/g, 'uptime');

const at = (ago) => `DATE_SUB(NOW(), INTERVAL ${ago})`;
const acct = (id, start, update, seconds, octets) => seed(`INSERT INTO radacct (acctsessionid, acctuniqueid, username, nasipaddress, acctstarttime, acctupdatetime, acctstoptime, acctsessiontime, acctinputoctets, acctoutputoctets, calledstationid, callingstationid, acctterminatecause, framedipaddress)
  VALUES ('${id}', '${id}', '${id}', '192.0.2.250', ${at(start)}, ${at(update)}, NULL, ${seconds}, ${octets}, ${octets}, '', '', '', '')`);
await acct('fr-stale', '1 HOUR', '1 HOUR', 0, 0);
await acct('fr-fresh', '1 MINUTE', '1 MINUTE', 0, 0);
await acct('fr-busy', '1 HOUR', '1 MINUTE', 3600, 1000);
await acct('fr-ancient', '30 DAY', '20 DAY', 3600, 1000);

const get = (note) => ({ method: 'GET', path: '/api/freeradius/status', actor: 'super', note, expect: { status: 200, success: true } });
const post = (action, note) => ({ method: 'POST', path: `/api/freeradius/${action}`, actor: 'super', note, expect: { status: 200, success: true } });
await scenario('freeradius: tanpa sesi', ['status', 'start', 'stop', 'restart', 'cleanup-stale'].map((action) =>
  ({ method: action === 'status' ? 'GET' : 'POST', path: `/api/freeradius/${action}`, note: action, expect: { status: 401 } })));
await scenario('freeradius: layanan', [
  get('berhenti'), post('start', 'mulai'), get('berjalan'), post('stop', 'berhenti'), get('sesudah berhenti'),
  post('restart', 'mulai ulang'), get('sesudah mulai ulang'), post('cleanup-stale', 'bersihkan'), post('cleanup-stale', 'kedua kali'), get('sesudah dibersihkan'),
]);

const commands = (side) => readFileSync(`${process.env.FR_STATES}/${side}.log`, 'utf8').trim().split('\n');
check('perintah layanan', commands('legacy'), commands('rust'));
if (commands('legacy').join() !== 'start,stop,restart') weak(`legacy ran ${commands('legacy').join()}`);

await compareTables(['radacct'], { unordered: ['radacct'] });
await finish();
