#!/bin/bash
# Rust yang MENGGANTUNG (proses hidup, tidak menjawab): batas waktu baca pada contoh Nginx. Hanya di VM dev, Nginx uji sendiri.
#   1. Dasar: waktu respons Rust sehat pada 5.000 baris lewat Nginx uji (p50/p95/p99/maks, c=1 dan c=4, 3 ulangan) dan bukti
#      bahwa Rust sehat TIDAK pernah fallback (tidak ada baris log dengan dua hulu).
#   2. Rust digantung (SIGSTOP): GET harus jatuh ke Node dalam < proxy_read_timeout + 1 s.
#   3. POST/PUT/DELETE tidak terpengaruh: ke Node saja, tidak dipotong oleh batas baca pendek (stub Node lambat 13 s: POST 201).
#   4. Batas yang diketahui: bila Node (cadangan) juga lambat di jalur baca > batas, GET dipotong (504).
#   EXAMPLE_SRC=<contoh Nginx yang diuji> RUST_BIN=… READ_TIMEOUT=10 bash 4d-timeout.sh
HERE=$(cd "$(dirname "$0")" && pwd)
R4D=${R4D:-/opt/rust-staging/4d-timeout}
# shellcheck disable=SC1091
source "$HERE/4d-stack.sh"
DB_NODE=rs_4d_one; DB_RUST=rs_4d_one
RT=${READ_TIMEOUT:-10}; REPS=${REPS:-3}; SECS=${SECONDS_PER:-15}
mkdir -p "$OUT"; exec > >(tee "$OUT/4d-timeout.out") 2>&1
trap 'kill -CONT $(cat "$R4D/rust.pid" 2>/dev/null) 2>/dev/null; kill_port $NP; kill_port $RP; stack_down; mysqlc -e "DROP DATABASE IF EXISTS rs_4d_one" 2>/dev/null; echo "(dibersihkan)"' EXIT
mem_ok() { [ "$(free -m | awk 'NR==2{print $7}')" -ge 1024 ] || { echo "STOP: memori tersedia < 1 GB"; exit 3; }; }
mem_ok; load_env; REAL_PM2=$(real_pm2); REAL_NGX=$(nginx_sum)
rm -rf "$R4D"; mkdir -p "$R4D"
mysqlc -e "DROP DATABASE IF EXISTS rs_4d_one; CREATE DATABASE rs_4d_one" || exit 1
mysqldump -h "$RS_DB_HOST" -P "$RS_DB_PORT" -u "$RS_DB_USER" --single-transaction --no-tablespaces rs_rust_k | mysqlc rs_4d_one || exit 1
mysqlc rs_4d_one -e "SET SESSION cte_max_recursion_depth=100000; INSERT INTO pppoe_areas (id,name,description,isActive,createdAt,updatedAt) WITH RECURSIVE s(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM s WHERE n<4940) SELECT CONCAT('dummy-',n), CONCAT('Area uji ',LPAD(n,6,'0')), CONCAT('Baris uji ',n), 1, '2026-01-01 00:00:00.000', '2026-01-01 00:00:00.000' FROM s"
say "baris: $(mysqlc -N rs_4d_one -e 'select count(*) from pppoe_areas')   contoh Nginx: ${EXAMPLE_SRC:-bawaan}   read timeout dugaan: ${RT}s"
redis_up && stub_up && nginx_up && cut_install && cut_env || exit 1
URL=http://localhost:3999
node_up 6399 "$URL" && rust_up "$URL" || { echo "GAGAL backend"; exit 1; }
echo PASANG | CUT apply > "$OUT/4d-timeout-apply.out" 2>&1; sleep 1
say "terpasang: $(grep -c 'proxy_read_timeout' "$R4D/nginx/snippets/salfanet-rust-areas.conf") baris proxy_read_timeout: $(grep -h proxy_read_timeout "$R4D/nginx/snippets/salfanet-rust-areas.conf" | tr -s ' ' | tr '\n' ' ')"
export COOKIE="next-auth.session-token=$(mint 1)"
dsec() { awk -v a="$1" -v b="$2" 'BEGIN{printf "%.2f", b-a}'; }
A=http://127.0.0.1:$XH/api/pppoe/areas; ALOG=$R4D/nginx/logs/salfanet-areas.log
fb_lines() { awk -F'|' '$5 ~ /,/' "$ALOG" | wc -l; }
: > "$ALOG"

say "== 1. dasar: Rust sehat pada 5.000 baris, lewat Nginx uji"
curl -s -o /dev/null -m 30 -H "cookie: $COOKIE" "$A"; curl -s -o /dev/null -m 30 -H "cookie: $COOKIE" "$A"
for c in 1 4; do for rep in $(seq 1 $REPS); do
  mem_ok; echo "   c=$c rep=$rep: $(node "$HERE/4d-load.mjs" "$A" $c $SECS | node -e 'const o=JSON.parse(require("fs").readFileSync(0,"utf8"));console.log(`n=${o.n} err=${o.errors}/${o.non2xx} p50=${o.p50.toFixed(0)} p95=${o.p95.toFixed(0)} p99=${o.p99.toFixed(0)} max=${o.max.toFixed(0)} ms rps=${o.rps} loaderCPU=${o.loaderCpuPct}%`)')"
done; done
total=$(wc -l < "$ALOG"); ok200=$(awk -F'|' '$3==200' "$ALOG" | wc -l); fb=$(fb_lines)
say "   permintaan di log: $total, status 200: $ok200, dengan fallback (dua hulu): $fb"
check "1. Rust sehat: tidak ada satu pun fallback dan semua 200" test "$fb" = 0 -a "$total" = "$ok200"
MAXMS=$(awk -F'|' '{print $4*1000}' "$ALOG" | sort -n | tail -1); say "   waktu terlama yang dicatat Nginx: ${MAXMS} ms (batas baca ${RT}000 ms)"
check "1. waktu terlama Rust sehat < batas baca / 10 (margin 10x)" bash -c "[ ${MAXMS%.*} -lt $((RT*100)) ]"

say "== 2. Rust digantung (SIGSTOP): GET harus jatuh ke Node dalam < $((RT+1)) s"
for i in 1 2 3; do
  sleep 11   # lewati fail_timeout dari percobaan sebelumnya
  kill -STOP "$(cat "$R4D/rust.pid")"; : > "$ALOG"
  T0=$(date +%s.%N); code=$(curl -s -o /dev/null -m 40 -w '%{http_code}' -H "cookie: $COOKIE" "$A"); T1=$(date +%s.%N)
  dt=$(dsec "$T0" "$T1"); line=$(tail -1 "$ALOG" | awk -F'|' '{print $5, $6}')
  say "   percobaan $i: HTTP $code setelah ${dt} s; hulu: $line"
  check "2.$i. 200 dari Node, rantai Rust lalu Node" bash -c "[ '$code' = 200 ] && echo '$line' | grep -q '^127.0.0.1:$RP, 127.0.0.1:$NP '"
  check "2.$i. waktu < $((RT+1)) s" awk -v d="$dt" -v m=$((RT+1)) 'BEGIN{exit !(d<m)}'
  kill -CONT "$(cat "$R4D/rust.pid")"
done
say "   Rust dilanjutkan; setelah fail_timeout GET kembali ke Rust:"; sleep 11
req "$A" -H "cookie: $COOKIE"; say "   -> HTTP $LAST_CODE hulu: $LAST_UP"
check "2. Rust pulih: GET kembali ke Rust saja" bash -c "[ '$LAST_CODE' = 200 ] && echo '$LAST_UP' | grep -q '^127.0.0.1:$RP 200\$'"

say "== 3. tulis tidak terpengaruh (Rust digantung)"
kill -STOP "$(cat "$R4D/rust.pid")"
for m in POST PUT DELETE; do
  T0=$(date +%s.%N); code=$(curl -s -o /dev/null -m 30 -w '%{http_code}' -X $m "$A"); T1=$(date +%s.%N); line=$(tail -1 "$ALOG" | awk -F'|' '{print $5}')
  say "   $m: HTTP $code setelah $(dsec "$T0" "$T1") s; hulu: $line"
  check "3. $m: hanya Node, cepat (< 2 s), tanpa Rust" bash -c "awk -v a=$T0 -v b=$T1 'BEGIN{exit !(b-a<2)}' && [ '$line' = '127.0.0.1:$NP' ]"
done
kill -CONT "$(cat "$R4D/rust.pid")"
say "   stub Node lambat 13 s (lebih lama dari batas baca ${RT}s), pengaturan terpasang apa adanya:"
node_down
cat > "$R4D/slow.js" <<'JS'
require('http').createServer((q, r) => setTimeout(() => { r.statusCode = q.method === 'POST' ? 201 : 200; r.setHeader('content-type', 'application/json'); r.end('{"slow":true}'); }, 13000)).listen(Number(process.argv[2]), '127.0.0.1');
JS
( setsid nohup /usr/bin/node "$R4D/slow.js" $NP >/dev/null 2>&1 < /dev/null & ); sleep 1
T0=$(date +%s.%N); code=$(curl -s -o /dev/null -m 40 -w '%{http_code}' -X POST -H "cookie: $COOKIE" "$A"); T1=$(date +%s.%N); dtw=$(dsec "$T0" "$T1")
say "   POST ke Node yang butuh 13 s: HTTP $code setelah $dtw s"
check "3. POST yang lambat (13 s > ${RT} s) TIDAK dipotong: 201" bash -c "[ '$code' = 201 ] && awk -v d=$dtw 'BEGIN{exit !(d>12)}'"

say "== 4. batas yang diketahui: Rust digantung DAN Node (cadangan) lebih lambat dari batas baca"
sleep 11; kill -STOP "$(cat "$R4D/rust.pid")"; : > "$ALOG"
T0=$(date +%s.%N); code=$(curl -s -o /dev/null -m 60 -w '%{http_code}' -H "cookie: $COOKIE" "$A"); T1=$(date +%s.%N)
say "   GET: HTTP $code setelah $(dsec "$T0" "$T1") s; hulu: $(tail -1 "$ALOG" | awk -F'|' '{print $5, $6}')"
kill -CONT "$(cat "$R4D/rust.pid")"; kill_port $NP
say "PM2 aplikasi tidak berubah: $(real_pm2)"
check "PM2 aplikasi tidak berubah" test "$(real_pm2)" = "$REAL_PM2"
check "/etc/nginx tidak berubah" test "$(nginx_sum)" = "$REAL_NGX"
say "lulus: $PASS  gagal: $FAIL"; [ "$FAIL" -eq 0 ]
