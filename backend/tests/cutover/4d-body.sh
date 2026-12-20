#!/bin/bash
# Badan GET /api/pppoe/areas: Node vs Rust pada SATU database uji yang sama (bukan dua salinan), pada 60 / 5.000 (/ 50.000) baris.
# Menyimpan badan penuh Node (tanpa cache), Node (cache Redis uji), dan Rust, lalu menunjukkan perbedaan pertama (4d-body-diff.mjs).
#   RUST_BIN=… SIZES="60 5000" bash 4d-body.sh        (hanya VM dev; berhenti bila memori tersedia < 1 GB)
HERE=$(cd "$(dirname "$0")" && pwd)
R4D=${R4D:-/opt/rust-staging/4d-body}
# shellcheck disable=SC1091
source "$HERE/4d-stack.sh"
DB_NODE=rs_4d_one; DB_RUST=${RUST_DB_NAME:-rs_4d_one}   # bawaan: satu database untuk kedua sisi; RUST_DB_NAME=rs_4d_two meniru uji lama (dua database)
SIZES=${SIZES:-"60 5000"}; NP2=3133
# createdAt/updatedAt dummy TETAP, sama di semua database. DUMMY_TS=NOW meniru uji lama (NOW(3) di tiap database, selisih milidetik).
TS="'2026-01-01 00:00:00.000'"; [ "${DUMMY_TS:-}" = NOW ] && TS="NOW(3)"
mkdir -p "$OUT"; exec > >(tee "$OUT/4d-body.out") 2>&1
trap 'kill_port $NP2; stack_down; mysqlc -e "DROP DATABASE IF EXISTS rs_4d_one; DROP DATABASE IF EXISTS rs_4d_two" 2>/dev/null; echo "(dibersihkan)"' EXIT
mem_ok() { [ "$(free -m | awk 'NR==2{print $7}')" -ge 1024 ] || { echo "STOP: memori tersedia < 1 GB"; exit 3; }; }
mem_ok
load_env; rm -rf "$R4D"; mkdir -p "$R4D"
for d in $(printf '%s\n' "$DB_NODE" "$DB_RUST" | sort -u); do
  mysqlc -e "DROP DATABASE IF EXISTS $d; CREATE DATABASE $d" || exit 1
  mysqldump -h "$RS_DB_HOST" -P "$RS_DB_PORT" -u "$RS_DB_USER" --single-transaction --no-tablespaces rs_rust_k | mysqlc "$d" || exit 1
done
redis_up || exit 1
URL=http://localhost:3999
node_up 6399 "$URL" || exit 1                      # Node tanpa cache (Redis tertutup)
( cd "$NODE_SRC" && DATABASE_URL=$(dburl rs_4d_one) NEXTAUTH_URL=$URL RADIUS_SERVER_IP=10.9.8.7 NODE_ENV=production CRON_SECRET=$(openssl rand -hex 32) \
    REDIS_HOST=127.0.0.1 REDIS_PORT=$RDP REDIS_URL=redis://127.0.0.1:$RDP HOSTNAME=127.0.0.1 PORT=$NP2 \
    setsid nohup /usr/bin/node .next/standalone/backend/server.js >"$R4D/node2.log" 2>&1 < /dev/null & )
for i in $(seq 1 40); do curl -s -o /dev/null -m 2 "http://127.0.0.1:$NP2/api/auth/session" && break; sleep 1; done
rust_up "$URL" || exit 1
export COOKIE="next-auth.session-token=$(mint 1)"
populate_db() { local db=$1 n=$2 base
  mysqlc "$db" -e "DELETE FROM pppoe_areas WHERE id LIKE 'dummy-%'"
  base=$(mysqlc -N "$db" -e "SELECT COUNT(*) FROM pppoe_areas"); [ "$n" -le "$base" ] && return 0
  mysqlc "$db" -e "SET SESSION cte_max_recursion_depth=100000; INSERT INTO pppoe_areas (id,name,description,isActive,createdAt,updatedAt) WITH RECURSIVE s(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM s WHERE n<$((n-base))) SELECT CONCAT('dummy-',n), CONCAT('Area uji ',LPAD(n,6,'0')), CONCAT('Baris uji ',n), 1, $TS, $TS FROM s"
}
populate() { local d; for d in $(printf '%s\n' "$DB_NODE" "$DB_RUST" | sort -u); do populate_db "$d" "$1"; sleep 1.2; done; }
get() { curl -s -m 180 -H "cookie: $COOKIE" -o "$2" -w "  %{http_code} %{size_download} byte  $3\n" "http://127.0.0.1:$1/api/pppoe/areas"; }
for N in $SIZES; do
  mem_ok; populate "$N"; redis-cli -p $RDP flushall >/dev/null
  say "== $(mysqlc -N $DB_NODE -e 'select count(*) from pppoe_areas') baris (database node: $DB_NODE, database rust: $DB_RUST)"
  [ "$DB_NODE" != "$DB_RUST" ] && say "   createdAt dummy pertama: node-db=$(mysqlc -N $DB_NODE -e "select createdAt from pppoe_areas where id='dummy-1'") rust-db=$(mysqlc -N $DB_RUST -e "select createdAt from pppoe_areas where id='dummy-1'")"
  get $NP  "$OUT/body-$N-node.json" "node tanpa cache"; get $RP "$OUT/body-$N-rust.json" "rust"; get $NP2 "$OUT/body-$N-nodecache.json" "node, cache kosong (mengisi)"
  get $NP2 "$OUT/body-$N-nodecache2.json" "node, dari cache"
  say "--- node (tanpa cache) vs rust"; node "$HERE/4d-body-diff.mjs" "$OUT/body-$N-node.json" "$OUT/body-$N-rust.json"
  say "--- node (tanpa cache) vs node (dari cache)"; node "$HERE/4d-body-diff.mjs" "$OUT/body-$N-node.json" "$OUT/body-$N-nodecache2.json" | head -4
done
