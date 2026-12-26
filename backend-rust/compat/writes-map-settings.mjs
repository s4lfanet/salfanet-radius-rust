// GET/PUT /api/settings/map on both backends, each on its own copy of the database.
import { compareTables, finish, scenario, seed } from './write-diff.mjs';

const URL = '/api/settings/map';
await seed('DELETE FROM map_settings');
const get = (note, actor = 'super', status = 200) => ({ method: 'GET', path: URL, actor, note, expect: { status }, future: [] });
const put = (body, note, status = 200, actor = 'super') => ({ method: 'PUT', path: URL, actor, body, note, expect: { status } });
const good = { defaultLat: -6.2, defaultLon: '106.8', defaultZoom: 15.9, mapTheme: 'dark', osrmApiUrl: 'http://osrm.example.test', followRoad: 'false' };

await scenario('izin', [get('tanpa sesi', null, 401), get('tanpa izin', 'viewer', 403), put(good, 'tanpa izin', 403, 'viewer')]);
await scenario('pengaturan', [
  get('dibuat dengan bawaan'),
  get('dibaca lagi'),
  put(good, 'ubah'),
  put({ defaultLat: 0, defaultLon: 108, defaultZoom: '1x' }, 'kosong kembali ke bawaan'),
  put({ ...good, defaultLat: 91 }, 'lintang salah', 400),
  put({ ...good, defaultLon: 'abc' }, 'bujur salah', 400),
  put({ ...good, defaultZoom: 21 }, 'zoom salah', 400),
  put({}, 'tanpa isian', 400),
  put({ ...good, mapTheme: 5 }, 'jenis salah', 500),
  get('akhir'),
]);
await compareTables(['map_settings']);
await seed('DELETE FROM map_settings');
await scenario('belum ada baris', [put(good, 'dibuat oleh PUT')]);
await compareTables(['map_settings']);
await finish();
