// Meringkas baris mentah 4d-dbcost.sh: median dan rentang p50/p95/p99 per kondisi, gerbang validitas, dan putusan.
// Putusan HANYA "valid" bila SEMUA gerbang terpenuhi; selain itu "tidak valid" disertai gerbang yang gagal.
//   node 4d-summarize.mjs runs.jsonl
import { readFileSync } from 'node:fs';

const runs = readFileSync(process.argv[2], 'utf8').trim().split('\n').filter(Boolean).map((l) => JSON.parse(l));
const median = (v) => { const s = [...v].sort((a, b) => a - b); const m = s.length >> 1; return s.length % 2 ? s[m] : (s[m - 1] + s[m]) / 2; };
const spread = (v) => ((Math.max(...v) - Math.min(...v)) / median(v)) * 100;
const f = (n, d = 1) => Number(n).toFixed(d);
const SPREAD_MAX = 15, LOADER_MAX = 60, IDLE_MAX = 15, MIN_REPS = 3;

const groups = new Map();
for (const r of runs) { const k = `${r.rows}|${r.scenario}`; (groups.get(k) || groups.set(k, []).get(k)).push(r); }
const sizes = [...new Set(runs.map((r) => r.rows))].sort((a, b) => a - b);
const scenarios = ['node-cache', 'node-nocache', 'rust'];

console.log('| baris | sisi | ulangan | p50 ms median (min-maks, rentang %) | p95 ms median (min-maks, rentang %) | p99 ms median (min-maks, rentang %) | rps median | byte/jawaban | galat+non2xx | CPU penggerak maks % | CPU VM idle sebelum maks % | koneksi DB maks |');
console.log('|---|---|---|---|---|---|---|---|---|---|---|---|');
const verdicts = [];
for (const n of sizes) {
  const bodyIds = new Set();
  const g = {};
  for (const s of scenarios) {
    const rs = groups.get(`${n}|${s}`) || [];
    g[s] = rs;
    if (!rs.length) continue;
    rs.forEach((r) => bodyIds.add(r.bodyId));
    const col = (k) => rs.map((r) => r[k]);
    const cell = (k) => `${f(median(col(k)))} (${f(Math.min(...col(k)))}-${f(Math.max(...col(k)))}, ${f(spread(col(k)))}%)`;
    console.log(`| ${n} | ${s} | ${rs.length} | ${cell('p50')} | ${cell('p95')} | ${cell('p99')} | ${f(median(col('rps')))} | ${rs[0].bytesPerResponse} | ${rs.reduce((a, r) => a + r.errors + r.non2xx, 0)} | ${f(Math.max(...col('loaderCpuPct')))} | ${Math.max(...col('idleCpuBefore'))} | ${Math.max(...col('dbConnMax'))} |`);
  }
  // gerbang validitas per ukuran tabel
  const fails = [];
  for (const s of scenarios) {
    const rs = g[s]; if (!rs.length) { fails.push(`${s}: tidak ada data`); continue; }
    if (rs.length < MIN_REPS) fails.push(`${s}: hanya ${rs.length} ulangan (< ${MIN_REPS})`);
    if (rs.some((r) => r.errors || r.non2xx)) fails.push(`${s}: ada galat atau jawaban non-2xx`);
    for (const k of ['p50', 'p95', 'p99']) { const sp = spread(rs.map((r) => r[k])); if (sp > SPREAD_MAX) fails.push(`${s}: rentang ${k} ${f(sp)}% > ${SPREAD_MAX}%`); }
    if (Math.max(...rs.map((r) => r.loaderCpuPct)) > LOADER_MAX) fails.push(`${s}: CPU penggerak > ${LOADER_MAX}%`);
    if (Math.max(...rs.map((r) => r.idleCpuBefore)) > IDLE_MAX) fails.push(`${s}: VM tidak idle sebelum uji (> ${IDLE_MAX}%)`);
  }
  if (bodyIds.size > 1) fails.push(`data tidak identik antar sisi (sidik jari badan: ${[...bodyIds].join(', ')})`);
  verdicts.push({ n, fails });
}
console.log('\nGerbang validitas (rentang <= 15% untuk p50/p95/p99 per sisi, tanpa galat, >= 3 ulangan, CPU penggerak <= 60%, VM idle <= 15% sebelum uji, badan jawaban identik):');
for (const v of verdicts) console.log(`- ${v.n} baris: ${v.fails.length ? 'TIDAK VALID. ' + v.fails.join('; ') : 'valid'}`);
console.log('\nBila sebuah ukuran "TIDAK VALID", angka p50/p95/p99 di atas tidak boleh dipakai untuk klaim peningkatan atau penurunan performa.');
