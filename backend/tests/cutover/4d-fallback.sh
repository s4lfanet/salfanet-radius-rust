#!/bin/bash
# Tahap 4D (b): bukti tanpa fallback dan bukti fallback, dibaca dari kolom upstream di log Nginx uji.
#   - Rust menjawab 401 (sesi tidak valid) dan 500 (skema database uji sengaja dirusak): Nginx TIDAK boleh memanggil Node.
#     Node di database yang utuh akan menjawab 200, jadi bila ada fallback akan kelihatan.
#   - Rust mati / lambat (timeout) / menjawab 502, 503, 504: GET jatuh ke Node dan berhasil.
#   - POST, PUT, DELETE, OPTIONS, PATCH tidak pernah sampai ke Rust (penghitung di sisi Rust, bukan hanya log Nginx).
#   RUST_BIN=/path/salfanet-api bash 4d-fallback.sh        (hanya VM dev)
HERE=$(cd "$(dirname "$0")" && pwd)
# shellcheck disable=SC1091
source "$HERE/4d-stack.sh"
mkdir -p "$OUT"
exec > >(tee "$OUT/4d-b-fallback.out") 2>&1
trap 'stack_down; [ -f "$R4D/fake.pid" ] && kill "$(cat "$R4D/fake.pid")" 2>/dev/null; echo "(dibersihkan)"' EXIT

load_env
REAL_PM2=$(real_pm2); REAL_NGX=$(nginx_sum)
rm -rf "$R4D"; mkdir -p "$R4D"
db_up || { echo "GAGAL membuat database uji"; exit 1; }
redis_up && stub_up && nginx_up && cut_install && cut_env
URL=http://localhost:$XH
node_up $RDP "$URL" && rust_up "$URL" || { echo "GAGAL menyalakan backend"; exit 1; }
echo PASANG | CUT apply >"$OUT/4d-b-apply.out" 2>&1
T=$(mint 2); COOKIE="cookie: next-auth.session-token=$T"
A=http://127.0.0.1:$XH/api/pppoe/areas
RPU="127.0.0.1:$RP"; NPU="127.0.0.1:$NP"
show() { printf '     -> HTTP %s | upstream: %s | log: %s\n' "$LAST_CODE" "$LAST_UP" "$LAST_LINE"; }
only_rust() { echo "$LAST_UP" | grep -q "$RPU" && ! echo "$LAST_UP" | grep -q "$NPU"; }
only_node() { echo "$LAST_UP" | grep -q "^$NPU " && ! echo "$LAST_UP" | grep -q "$RPU"; }
code_only_rust() { [ "$LAST_CODE" = "$1" ] && only_rust; }
chain_ok() { [ "$LAST_CODE" = 200 ] && echo "$LAST_UP" | grep -q "^$RPU, $NPU "; }
chain_st() { [ "$LAST_CODE" = 200 ] && echo "$LAST_UP" | grep -q "^$RPU, $NPU $1, 200\$"; }

# Pelayan palsu di port Rust: FAKE=<status>|hang|count. Mencatat setiap metode yang diterimanya.
fake_up() { # status|hang
  cat > "$R4D/fake.js" <<'JS'
const mode = process.argv[3];
require('http').createServer((q, r) => {
  require('fs').appendFileSync(process.argv[4], q.method + ' ' + q.url + '\n');
  if (mode === 'hang') return;
  r.statusCode = Number(mode); r.setHeader('content-type', 'application/json'); r.end('{"fake":true}');
}).listen(Number(process.argv[2]), '127.0.0.1');
JS
  : > "$R4D/fake.log"
  ( setsid nohup /usr/bin/node "$R4D/fake.js" $RP "$1" "$R4D/fake.log" >/dev/null 2>&1 < /dev/null & echo $! > "$R4D/fake.pid" ); sleep 1
}
fake_down() { [ -f "$R4D/fake.pid" ] && kill "$(cat "$R4D/fake.pid")" 2>/dev/null; rm -f "$R4D/fake.pid"; sleep 0.5; }
node_direct() { curl -s -o /dev/null -m 10 -w '%{http_code}' -H "$COOKIE" "http://127.0.0.1:$NP/api/pppoe/areas"; }

say "== 0. dasar: Rust dan Node sehat"
req "$A" -H "$COOKIE"; show
check "0. GET lewat Nginx: 200 dari Rust saja" code_only_rust 200
check "0. Node langsung (database utuh) menjawab 200" test "$(node_direct)" = 200

say "== 1. Rust menjawab 401 (tanpa cookie): tidak ada fallback"
req "$A"; show
check "1. 401, hulu hanya Rust" code_only_rust 401
req "$A" -H "cookie: next-auth.session-token=bukan-token-yang-sah"; show
check "1. token rusak: 401, hulu hanya Rust" code_only_rust 401
req "$A" -H "cookie: next-auth.session-token=$(echo "$T" | rev)"; show
check "1. token dibalik: 401, hulu hanya Rust" code_only_rust 401

say "== 2. Rust menjawab 500 (tabel pppoe_areas di database uji Rust diganti namanya): tidak ada fallback"
mysqlc -e "RENAME TABLE $DB_RUST.pppoe_areas TO $DB_RUST.pppoe_areas_rusak" || { bad "gagal merusak skema uji"; }
req "$A" -H "$COOKIE"; show
check "2. 500, hulu hanya Rust (status hulu 500)" code_only_rust 500
check "2. pembanding: Node langsung di database utuh masih 200, jadi fallback akan terlihat sebagai 200" test "$(node_direct)" = 200
for i in 1 2 3 4 5; do req "$A" -H "$COOKIE"; code_only_rust 500 || { bad "2. ulangan $i bukan 500 hulu-Rust-saja ($LAST_CODE $LAST_UP)"; break; }; done
check "2. lima ulangan: tetap 500 dan Node tidak pernah dipanggil" test "$FAIL" = 0
mysqlc -e "RENAME TABLE $DB_RUST.pppoe_areas_rusak TO $DB_RUST.pppoe_areas"
req "$A" -H "$COOKIE"; check "2. skema dipulihkan: 200 lagi dari Rust" code_only_rust 200

say "== 3. Rust mati: GET jatuh ke Node (hulu: Rust lalu Node), tulis tidak berpindah"
rust_down
req "$A" -H "$COOKIE"; show
check "3. mati: 200 dari Node, rantai hulu Rust lalu Node" chain_ok
req "$A" -H "$COOKIE" -I; show
# Nginx menahan Rust di luar selama fail_timeout (10 s) setelah satu kegagalan, jadi HEAD berikutnya langsung ke Node.
served_by_node() { [ "$LAST_CODE" = 200 ] && echo "$LAST_UP" | grep -Eq "(^|, )$NPU 200\$"; }
check "3. HEAD dengan Rust mati: dilayani Node (200); Rust sudah ditahan di luar oleh fail_timeout" served_by_node

say "== 4. Rust menjawab 502 / 503 / 504: fallback; 500 dan 401: bukan fallback (palsu di port Rust)"
for st in 502 503 504; do
  fake_up $st; sleep 11   # lewati fail_timeout 10 s dari percobaan sebelumnya
  req "$A" -H "$COOKIE"; show
  check "4. Rust $st: 200 dari Node, rantai Rust lalu Node" chain_st $st
  fake_down
done
for st in 500 401 404; do
  fake_up $st; sleep 11
  req "$A" -H "$COOKIE"; show
  check "4. Rust $st: diteruskan apa adanya, Node tidak dipanggil" code_only_rust $st
  fake_down
done

say "== 5. Rust menggantung (timeout)"
fake_up hang; sleep 11
T0=$(date +%s); LAST_CODE=$(curl -sk -o /dev/null -m 8 -w '%{http_code}' -H "$COOKIE" "$A"); T1=$(date +%s)
say "     dengan proxy_read_timeout 300s (isi contoh Nginx apa adanya): klien menunggu $((T1-T0)) s dan mendapat HTTP $LAST_CODE (curl -m 8)"
check "5a. dengan pengaturan contoh (read timeout 300 s) fallback BELUM terjadi dalam 8 s (dicatat apa adanya)" test "$LAST_CODE" = 000
# Mekanismenya dibuktikan di Nginx uji ini saja, dengan batas baca 3 s (BUKAN pengaturan yang akan dipasang).
sed -i 's/proxy_read_timeout 300s;/proxy_read_timeout 3s;/' "$R4D/nginx/snippets/salfanet-rust-areas.conf"; $NGX -s reload; sleep 1
: > "$LOG"; : > "$ALOG"; T0=$(date +%s); LAST_CODE=$(curl -s -o /dev/null -m 30 -w '%{http_code}' -H "$COOKIE" "$A"); T1=$(date +%s); sleep 0.3; LAST_UP=$(tail -1 "$ALOG" | awk -F'|' '{print $5, $6}')
say "     dengan read timeout 3 s (hanya di uji): HTTP $LAST_CODE setelah $((T1-T0)) s; hulu: $LAST_UP"
check "5b. mekanisme timeout: 200 dari Node, rantai Rust lalu Node" chain_ok
sed -i 's/proxy_read_timeout 3s;/proxy_read_timeout 300s;/' "$R4D/nginx/snippets/salfanet-rust-areas.conf"; $NGX -s reload; fake_down

say "== 6. metode tulis tidak pernah ke Rust (penghitung di sisi Rust)"
sleep 11; fake_up 200; sleep 1
for m in GET HEAD POST PUT DELETE OPTIONS PATCH; do
  req "$A" -X $m $([ $m = HEAD ] && echo -I); printf '     %-7s -> HTTP %s | upstream: %s\n' "$m" "$LAST_CODE" "$LAST_UP"
done
say "     yang DITERIMA pelayan di port Rust: $(tr '\n' ';' < "$R4D/fake.log")"
check "6. Rust hanya menerima GET dan HEAD" test "$(sort "$R4D/fake.log" | tr '\n' ' ')" = "GET /api/pppoe/areas HEAD /api/pppoe/areas "
fake_down
say "     sama, dengan Rust mati:"
rust_down
for m in POST PUT DELETE OPTIONS PATCH; do
  req "$A" -X $m; printf '     %-7s -> HTTP %s | upstream: %s\n' "$m" "$LAST_CODE" "$LAST_UP"
  check "6. $m dengan Rust mati: hanya Node dicoba, tanpa Rust" only_node
done

say "PM2 aplikasi tidak berubah: $(real_pm2)"
check "PM2 aplikasi tidak berubah" test "$(real_pm2)" = "$REAL_PM2"
check "/etc/nginx tidak berubah" test "$(nginx_sum)" = "$REAL_NGX"
say "lulus: $PASS  gagal: $FAIL"
[ "$FAIL" -eq 0 ]
