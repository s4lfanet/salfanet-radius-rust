// Membandingkan dua badan jawaban GET /api/pppoe/areas (Node vs Rust) dan menunjukkan perbedaan pertama.
//   node 4d-body-diff.mjs <node.json> <rust.json>
// Mencetak: ukuran, sha256, byte pertama yang berbeda (dengan konteks), lalu perbandingan terstruktur: jumlah baris, urutan
// kunci, indeks baris pertama yang berbeda beserta kunci dan nilai Node vs Rust, dan apakah urutan saja yang berbeda.
import { readFileSync } from 'node:fs';
import { createHash } from 'node:crypto';

const [fa, fb] = process.argv.slice(2);
const a = readFileSync(fa), b = readFileSync(fb);
const h = (x) => createHash('sha256').update(x).digest('hex').slice(0, 16);
console.log(`node: ${a.length} byte sha ${h(a)}\nrust: ${b.length} byte sha ${h(b)}\nbyte demi byte sama: ${a.equals(b)}`);
if (a.equals(b)) process.exit(0);
let i = 0; while (i < a.length && i < b.length && a[i] === b[i]) i++;
const ctx = (x) => JSON.stringify(x.subarray(Math.max(0, i - 60), i + 80).toString());
console.log(`byte pertama berbeda di offset ${i}\n  node: ${ctx(a)}\n  rust: ${ctx(b)}`);
const ja = JSON.parse(a), jb = JSON.parse(b);
const list = (j) => (Array.isArray(j) ? j : j.areas);
const la = list(ja), lb = list(jb);
console.log(`kunci tingkat atas node: ${Object.keys(ja)} | rust: ${Object.keys(jb)}`);
console.log(`jumlah baris node: ${la.length} rust: ${lb.length}`);
const keys = (r) => Object.keys(r).join(',');
console.log(`urutan kunci baris pertama node: ${keys(la[0])} | rust: ${keys(lb[0])}`);
let first = -1; for (let k = 0; k < Math.min(la.length, lb.length); k++) if (JSON.stringify(la[k]) !== JSON.stringify(lb[k])) { first = k; break; }
if (first >= 0) {
  console.log(`baris pertama berbeda: indeks ${first}`);
  console.log('  node:', JSON.stringify(la[first]));
  console.log('  rust:', JSON.stringify(lb[first]));
  for (const key of new Set([...Object.keys(la[first]), ...Object.keys(lb[first])]))
    if (JSON.stringify(la[first][key]) !== JSON.stringify(lb[first][key])) console.log(`  kunci ${key}: node=${JSON.stringify(la[first][key])} rust=${JSON.stringify(lb[first][key])}`);
}
let diffRows = 0; for (let k = 0; k < Math.min(la.length, lb.length); k++) if (JSON.stringify(la[k]) !== JSON.stringify(lb[k])) diffRows++;
console.log(`baris yang berbeda pada indeks yang sama: ${diffRows} dari ${Math.min(la.length, lb.length)}`);
const norm = (l) => l.map((r) => JSON.stringify(r)).sort().join('\n');
console.log(`isi sama bila diurutkan (hanya urutan berbeda): ${norm(la) === norm(lb)}`);
const idx = (l) => l.map((r) => r.id ?? r.name);
const same = idx(la).every((v, k) => v === idx(lb)[k]);
console.log(`urutan id sama: ${same}`);
