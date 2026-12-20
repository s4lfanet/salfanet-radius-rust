#!/bin/bash
# Tahap 4D (a): HTTPS ujung ke ujung dengan sertifikat uji sendiri. Cookie sesi `__Secure-next-auth.session-token` dan
# `next-auth.session-token` (tanpa awalan) dan tanpa cookie, ke Node dan ke Rust yang SAMA persis lewat Nginx uji,
# dengan NEXTAUTH_URL https (secure_cookies aktif) dan http (tidak aktif).
#   RUST_BIN=/path/salfanet-api bash 4d-https.sh        (hanya VM dev)
HERE=$(cd "$(dirname "$0")" && pwd)
# shellcheck disable=SC1091
source "$HERE/4d-stack.sh"
mkdir -p "$OUT"
exec > >(tee "$OUT/4d-a-https.out") 2>&1
trap 'stack_down; echo "(dibersihkan)"' EXIT

load_env
REAL_PM2=$(real_pm2); REAL_NGX=$(nginx_sum); REAL_NGX_PID=$(cat /run/nginx.pid 2>/dev/null)
say "biner: $("$RUST_BIN" --version 2>&1 | head -1); sha256 $(sha256sum "$RUST_BIN" | cut -d' ' -f1)"
say "PM2 aplikasi sebelum: $REAL_PM2"
rm -rf "$R4D"; mkdir -p "$R4D"
db_up || { echo "GAGAL membuat database uji"; exit 1; }
redis_up && stub_up && nginx_up && cut_install && cut_env
T=$(mint 2)
URL_S=https://127.0.0.1:$XS/api/pppoe/areas
URL_H=http://127.0.0.1:$XH/api/pppoe/areas

# Satu kasus: kode, hulu, dan sidik jari badan bila 200.
case_run() { # NEXTAUTH_URL-skema backend listener(https|http) cookie-name(or -)
  local cfg=$1 who=$2 lis=$3 cn=$4 h=() u=$URL_S
  [ "$lis" = http ] && u=$URL_H
  [ "$cn" != "-" ] && h=(-H "cookie: $cn=$T")
  req "$u" "${h[@]}"
  local body=""; [ "$LAST_CODE" = 200 ] && body=$(sha256sum "$R4D/body.out" | cut -c1-12)
  printf '| %-5s | %-5s | %-4s | %-34s | %s | %-22s | %s |\n' "$cfg" "$lis" "$who" "$cn" "$LAST_CODE" "$LAST_UP" "${body:--}" | tee -a "$OUT/4d-a-table.md"
  CASE_CODE=$LAST_CODE; CASE_UP=$LAST_UP
}
declare -A CODE
: > "$OUT/4d-a-table.md"
echo '| NEXTAUTH_URL | listener Nginx | backend | cookie | HTTP | hulu (addr status) | badan (sha256 12) |' | tee -a "$OUT/4d-a-table.md"
echo '|---|---|---|---|---|---|---|' | tee -a "$OUT/4d-a-table.md"
COOKIES="__Secure-next-auth.session-token next-auth.session-token -"
for cfg in https http; do
  url=$cfg://localhost:$XS
  node_down; rust_down
  node_up $RDP "$url" || { bad "Node tidak hidup ($cfg)"; continue; }
  rust_up "$url" || { bad "Rust tidak hidup ($cfg)"; continue; }
  if grep -q 'rust-cutover.sh' "$R4D/nginx/sites/salfanet"; then CUT rollback >"$OUT/4d-a-rollback-$cfg.out" 2>&1; fi
  for lis in https http; do for cn in $COOKIES; do
    case_run $cfg node $lis $cn; CODE[$cfg,$lis,node,$cn]=$CASE_CODE
  done; done
  echo PASANG | CUT apply >"$OUT/4d-a-apply-$cfg.out" 2>&1; sleep 1
  for lis in https http; do for cn in $COOKIES; do
    case_run $cfg rust $lis $cn; CODE[$cfg,$lis,rust,$cn]=$CASE_CODE
    check "(NEXTAUTH_URL $cfg, listener $lis, $cn) Rust lewat Nginx: hulu pertama adalah Rust (:$RP)" bash -c "echo '$CASE_UP' | grep -q '^127.0.0.1:$RP'"
  done; done
done

say
for cfg in https http; do for lis in https http; do for cn in $COOKIES; do
  nk=${CODE[$cfg,$lis,node,$cn]:-n}; rk=${CODE[$cfg,$lis,rust,$cn]:-r}
  if [ "$nk" = "$rk" ] && [[ "$nk" =~ ^[1-5][0-9][0-9]$ ]]; then ok "(NEXTAUTH_URL $cfg, listener $lis, $cn) Node dan Rust sama: $nk"
  else bad "(NEXTAUTH_URL $cfg, listener $lis, $cn) Node dan Rust BERBEDA atau tidak ada jawaban: node=$nk rust=$rk"; fi
  [ "${rk:-500}" -lt 500 ] 2>/dev/null || bad "(NEXTAUTH_URL $cfg, listener $lis, $cn) Rust menjawab 5xx: $rk"
done; done; done
check "NEXTAUTH_URL https, listener https: cookie __Secure- diterima Rust (200)" test "${CODE[https,https,rust,__Secure-next-auth.session-token]:-}" = 200
check "NEXTAUTH_URL https, listener https: cookie tanpa awalan ditolak Rust dengan 401 (bukan 500)" test "${CODE[https,https,rust,next-auth.session-token]:-}" = 401
check "NEXTAUTH_URL http, listener http: cookie tanpa awalan diterima Rust (200)" test "${CODE[http,http,rust,next-auth.session-token]:-}" = 200
check "NEXTAUTH_URL http, listener http: cookie __Secure- ditolak Rust dengan 401 (bukan 500)" test "${CODE[http,http,rust,__Secure-next-auth.session-token]:-}" = 401
check "tanpa cookie: Rust 401 di semua konfigurasi" bash -c "[ '${CODE[https,https,rust,-]:-}' = 401 ] && [ '${CODE[http,http,rust,-]:-}' = 401 ] && [ '${CODE[https,http,rust,-]:-}' = 401 ] && [ '${CODE[http,https,rust,-]:-}' = 401 ]"

say "TLS yang dipakai: $(echo | openssl s_client -connect 127.0.0.1:$XS -servername localhost 2>/dev/null | grep -E 'Protocol|Cipher' | head -2 | tr -s ' ' | tr '\n' ';')"
say "badan 401 (Rust): $(curl -sk -m 5 "$URL_S" | cut -c1-120)"
say "PM2 aplikasi sesudah: $(real_pm2)"
check "PM2 aplikasi tidak berubah" test "$(real_pm2)" = "$REAL_PM2"
check "/etc/nginx tidak berubah" test "$(nginx_sum)" = "$REAL_NGX"
check "master Nginx aplikasi sama" test "$(cat /run/nginx.pid 2>/dev/null)" = "$REAL_NGX_PID"
say "lulus: $PASS  gagal: $FAIL"
[ "$FAIL" -eq 0 ]
