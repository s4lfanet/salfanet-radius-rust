// Penggerak beban satu proses, tanpa dependensi, dijalankan DI VM terhadap 127.0.0.1 (tanpa jaringan di tengah).
// Putaran tertutup: `conns` koneksi keep-alive, masing-masing mengirim permintaan berikutnya setelah badan jawaban habis dibaca.
// Mencetak SATU baris JSON: jumlah, galat, non-2xx, byte, p50/p95/p99 (ms, tepat dari semua sampel), rps, dan CPU penggerak.
//
//   COOKIE='next-auth.session-token=…' node 4d-load.mjs <url> <conns> <seconds>
//
// Cookie dibaca dari lingkungan dan tidak dicetak.
import http from 'node:http';
import { performance } from 'node:perf_hooks';

const [url, connsArg, secondsArg] = process.argv.slice(2);
const conns = Number(connsArg), seconds = Number(secondsArg);
const u = new URL(url);
const agent = new http.Agent({ keepAlive: true, maxSockets: conns });
const headers = process.env.COOKIE ? { cookie: process.env.COOKIE } : {};
const lat = [];
let errors = 0, non2xx = 0, bytes = 0;
const cpu0 = process.cpuUsage(), t0 = performance.now();
const end = t0 + seconds * 1000;

const one = () =>
  new Promise((resolve) => {
    const s = performance.now();
    const req = http.get({ host: u.hostname, port: u.port, path: u.pathname + u.search, agent, headers }, (res) => {
      if (res.statusCode < 200 || res.statusCode > 299) non2xx++;
      res.on('data', (c) => (bytes += c.length));
      res.on('end', () => { lat.push(performance.now() - s); resolve(); });
      res.on('error', () => { errors++; resolve(); });
    });
    req.setTimeout(60000, () => req.destroy(new Error('timeout')));
    req.on('error', () => { errors++; resolve(); });
  });
const worker = async () => { while (performance.now() < end) await one(); };
await Promise.all(Array.from({ length: conns }, worker));

const wall = (performance.now() - t0) / 1000;
const cpu = process.cpuUsage(cpu0);
lat.sort((a, b) => a - b);
const pct = (p) => (lat.length ? lat[Math.min(lat.length - 1, Math.ceil((p / 100) * lat.length) - 1)] : null);
console.log(JSON.stringify({
  url: `${u.host}${u.pathname}`, conns, seconds: Number(wall.toFixed(2)), n: lat.length, errors, non2xx,
  bytesPerResponse: lat.length ? Math.round(bytes / lat.length) : 0, rps: Number((lat.length / wall).toFixed(1)),
  p50: pct(50), p95: pct(95), p99: pct(99), max: lat.length ? lat[lat.length - 1] : null,
  loaderCpuPct: Number((((cpu.user + cpu.system) / 1000 / (wall * 1000)) * 100).toFixed(1)),
}));
agent.destroy();
