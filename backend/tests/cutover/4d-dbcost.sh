#!/bin/bash
# Tahap 4D (c): biaya database GET /api/pppoe/areas. Rust membaca database di SETIAP permintaan (tanpa cache Redis);
# Node memakai cache Redis (`pppoe:areas`). Tiga sisi diukur pada 3 ukuran tabel, berselang-seling, di VM yang sama lewat
# loopback (penggerak beban di VM, tanpa jaringan):
#   node-cache    Node dengan Redis uji sendiri (cache aktif, kondisi nyata)
#   node-nocache  Node dengan Redis tertutup (cache gagal-buka, selalu ke database; padanan adil untuk Rust)
#   rust          biner rilis yang diuji
# createdAt/updatedAt dummy TETAP (bukan NOW(3)): dengan NOW(3) tiap database mendapat waktu berbeda dan badan Node dan Rust
# tidak bisa identik (doc 32). Data dummy hanya di database uji rs_4d_node dan rs_4d_rust (dibuat dan dibuang oleh skrip ini), bukan data nyata.
#   RUST_BIN=/path/salfanet-api REPS=5 SECONDS_PER=15 CONNS=4 bash 4d-dbcost.sh      (hanya VM dev)
HERE=$(cd "$(dirname "$0")" && pwd)
# shellcheck disable=SC1091
source "$HERE/4d-stack.sh"
REPS=${REPS:-5}; SECS=${SECONDS_PER:-15}; CONNS=${CONNS:-4}; SIZES=${SIZES:-"60 5000 50000"}
NP2=3133
mkdir -p "$OUT"
exec > >(tee "$OUT/4d-c-dbcost.out") 2>&1
RUNS=$OUT/4d-c-runs.jsonl; : > "$RUNS"
trap 'stack_down; kill_port $NP2; echo "(dibersihkan)"' EXIT

load_env
REAL_PM2=$(real_pm2); REAL_NGX=$(nginx_sum)
rm -rf "$R4D"; mkdir -p "$R4D"
db_up || { echo "GAGAL membuat database uji"; exit 1; }
redis_up || { echo "GAGAL Redis uji"; exit 1; }
URL=http://localhost:3999    # NEXTAUTH_URL (http): cookie tanpa awalan
node_up $RDP "$URL" || { echo "GAGAL Node"; exit 1; }
( cd "$NODE_SRC" && DATABASE_URL=$(dburl $DB_NODE) NEXTAUTH_URL=$URL RADIUS_SERVER_IP=10.9.8.7 NODE_ENV=production CRON_SECRET=$(openssl rand -hex 32) \
    REDIS_HOST=127.0.0.1 REDIS_PORT=6399 REDIS_URL=redis://127.0.0.1:6399 HOSTNAME=127.0.0.1 PORT=$NP2 \
    setsid nohup /usr/bin/node .next/standalone/backend/server.js >"$R4D/node2.log" 2>&1 < /dev/null & echo $! > "$R4D/node2.pid" )
for i in $(seq 1 40); do curl -s -o /dev/null -m 2 "http://127.0.0.1:$NP2/api/auth/session" && break; sleep 1; done
rust_up "$URL" || { echo "GAGAL Rust"; exit 1; }
T=$(mint 3); export COOKIE="next-auth.session-token=$T"
say "biner: $("$RUST_BIN" --version 2>&1 | head -1); sha256 $(sha256sum "$RUST_BIN" | cut -d' ' -f1)"
say "memori bebas: $(free -m | awk 'NR==2{print $7" MB"}'); CPU: $(nproc) inti"
say "versi MySQL uji: $(mysqlc -N -e 'select version()')"

ENDPOINTS="node-cache:$NP:$DB_NODE node-nocache:$NP2:$DB_NODE rust:$RP:$DB_RUST"
populate() { # db total
  local db=$1 n=$2 base
  mysqlc "$db" -e "DELETE FROM pppoe_areas WHERE id LIKE 'dummy-%'"
  base=$(mysqlc -N "$db" -e "SELECT COUNT(*) FROM pppoe_areas")
  [ "$n" -le "$base" ] && return 0
  mysqlc "$db" -e "SET SESSION cte_max_recursion_depth=100000; INSERT INTO pppoe_areas (id,name,description,isActive,createdAt,updatedAt) WITH RECURSIVE s(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM s WHERE n<$((n-base))) SELECT CONCAT('dummy-',n), CONCAT('Area uji ',LPAD(n,6,'0')), CONCAT('Baris uji ',n), 1, '2026-01-01 00:00:00.000', '2026-01-01 00:00:00.000' FROM s"
}
busy_pct() { # CPU seluruh VM selama 3 s, dalam persen
  local a b; a=($(head -1 /proc/stat)); sleep 3; b=($(head -1 /proc/stat))
  local ta=0 tb=0 i; for i in 1 2 3 4 5 6 7 8; do ta=$((ta+a[i])); tb=$((tb+b[i])); done
  echo $(( 100 * ( (tb-ta) - (b[4]-a[4]) ) / (tb-ta) ))
}
wait_idle() { # tunggu VM di bawah 15% (sampai ~45 s); cetak nilai terakhir
  local i v=100; for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15; do v=$(busy_pct); [ "$v" -le 15 ] && break; done; echo "$v"
}
dbconn_max() { # db seconds -> koneksi terbanyak yang terlihat (cuplikan tiap 0,2 s)
  local db=$1 end=$((SECONDS_NOW+$2)) m=0 c
  while [ "$(date +%s)" -lt "$end" ]; do c=$(mysqlc -N -e "select count(*) from information_schema.processlist where db='$db'" 2>/dev/null); [ "${c:-0}" -gt "$m" ] && m=$c; sleep 0.2; done; echo $m
}

for N in $SIZES; do
  secs=$SECS; [ "$N" -ge 5000 ] && secs=$((SECS*2)); [ "$N" -ge 50000 ] && secs=$((SECS*3))   # jawaban besar: lebih lama supaya sampel cukup
  say "== tabel pppoe_areas berisi $N baris (database uji; dummy bila di atas isi asli)"
  populate $DB_NODE "$N"; populate $DB_RUST "$N"
  redis-cli -p $RDP flushall >/dev/null
  rows_n=$(mysqlc -N $DB_NODE -e "select count(*) from pppoe_areas"); rows_r=$(mysqlc -N $DB_RUST -e "select count(*) from pppoe_areas")
  say "   baris: node-db=$rows_n rust-db=$rows_r"
  # gerbang (e): data identik di kedua sisi (badan jawaban sama persis)
  for e in $ENDPOINTS; do n=${e%%:*}; r=${e#*:}; port=${r%%:*}
    curl -s -m 120 -H "cookie: $COOKIE" "http://127.0.0.1:$port/api/pppoe/areas" | sha256sum | cut -c1-16 > "$R4D/id-$n"
  done
  say "   sidik jari badan: node-cache=$(cat $R4D/id-node-cache) node-nocache=$(cat $R4D/id-node-nocache) rust=$(cat $R4D/id-rust)"
  for e in $ENDPOINTS; do n=${e%%:*}; r=${e#*:}; port=${r%%:*}                      # pemanasan
    for i in 1 2 3; do curl -s -o /dev/null -m 120 -H "cookie: $COOKIE" "http://127.0.0.1:$port/api/pppoe/areas"; done
  done
  for rep in $(seq 1 "$REPS"); do
    for e in $ENDPOINTS; do
      n=${e%%:*}; r=${e#*:}; port=${r%%:*}; db=${r#*:}
      idle=$(wait_idle)
      SECONDS_NOW=$(date +%s)
      ( dbconn_max "$db" $((secs+1)) > "$R4D/dbmax" ) &
      dbpid=$!
      line=$(node "$HERE/4d-load.mjs" "http://127.0.0.1:$port/api/pppoe/areas" "$CONNS" "$secs")
      wait "$dbpid"
      echo "$line" | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>{const o=JSON.parse(s);o.scenario=process.argv[1];o.rows=Number(process.argv[2]);o.rep=Number(process.argv[3]);o.idleCpuBefore=Number(process.argv[4]);o.dbConnMax=Number(process.argv[5]);o.bodyId=process.argv[6];console.log(JSON.stringify(o))})' \
        "$n" "$rows_r" "$rep" "$idle" "$(cat "$R4D/dbmax")" "$(cat "$R4D/id-$n")" >> "$RUNS"
      tail -1 "$RUNS" | node -e 'const o=JSON.parse(require("fs").readFileSync(0,"utf8"));console.log(`   N=${o.rows} rep ${o.rep} ${o.scenario.padEnd(12)} n=${o.n} err=${o.errors}/${o.non2xx} p50=${o.p50?.toFixed(1)} p95=${o.p95?.toFixed(1)} p99=${o.p99?.toFixed(1)} ms rps=${o.rps} loaderCPU=${o.loaderCpuPct}% idleBefore=${o.idleCpuBefore}% dbConnMax=${o.dbConnMax} bytes=${o.bytesPerResponse}`)'
    done
  done
done
say "PM2 aplikasi tidak berubah: $(real_pm2)"
check "PM2 aplikasi tidak berubah" test "$(real_pm2)" = "$REAL_PM2"
check "/etc/nginx tidak berubah" test "$(nginx_sum)" = "$REAL_NGX"
say "mentah: $RUNS"
node "$HERE/4d-summarize.mjs" "$RUNS" | tee "$OUT/4d-c-summary.md"
[ "$FAIL" -eq 0 ]
