#!/bin/bash
# Tahap 4D, bagian a-c: HTTPS ujung ke ujung, bukti tanpa fallback, biaya DB. Hanya di VM dev, di staging terisolasi.
# Dipakai dengan `source` oleh 4d-https.sh, 4d-fallback.sh dan 4d-dbcost.sh; tidak menjalankan apa-apa sendiri.
#
# Yang dibuat (semua di bawah $R4D, semuanya dibersihkan oleh `stack_down`):
#   - dua database uji baru rs_4d_node dan rs_4d_rust (salinan rs_node_k dan rs_rust_k), bukan database aplikasi
#   - Redis uji sendiri di 127.0.0.1:6391 (bukan 6379)
#   - Node (build standalone di $NODE_SRC) di 3131, Rust (biner rilis $RUST_BIN) di 3132, stub frontend di 3130
#   - Nginx uji sendiri: HTTPS 127.0.0.1:8447 (sertifikat uji sendiri) dan HTTP 127.0.0.1:8448, dari situs salfanet.conf asli
# Tidak menyentuh Nginx/PM2/Redis/database aplikasi. Rahasia dibaca dari berkas uji di VM dan tidak pernah dicetak.
#
# Lingkungan (semua berisi nilai bawaan yang aman; tidak ada alamat nyata di berkas ini):
#   RUST_BIN   biner salfanet-api yang diuji (wajib)
#   NODE_COPY  salinan repo Node dengan pengait terpasang (untuk deploy/nginx/salfanet.conf dan update-lib.sh)
#   SRC        klon repo ini
set -u
R4D=${R4D:-/opt/rust-staging/4d}
RS=/opt/rust-staging
SRC=${SRC:-$RS/src-rust}
NODE_COPY=${NODE_COPY:-$RS/node-copy}
NODE_SRC=${NODE_SRC:-$RS/src/backend}
FIX=${FIX:-$RS/fixtures_k.json}
RUST_BIN=${RUST_BIN:?RUST_BIN}
OUT=${OUT:-$RS/results-4d-v2}
NP=3131; RP=3132; FP=3130; XS=8447; XH=8448; RDP=6391
DB_NODE=rs_4d_node; DB_RUST=rs_4d_rust
NGX="nginx -p $R4D/nginx -c $R4D/nginx/conf/nginx.conf"
PASS=0; FAIL=0
say()   { echo "$*"; }
ok()    { PASS=$((PASS+1)); echo "ok   $*"; }
bad()   { FAIL=$((FAIL+1)); echo "FAIL $*"; }
check() { local l=$1; shift; if "$@"; then ok "$l"; else bad "$l"; fi; }
PM2LIST='let s="";process.stdin.on("data",d=>s+=d).on("end",()=>console.log(JSON.parse(s).map(p=>p.name+":"+p.pm2_env.restart_time+":"+p.pm2_env.status).join(" ")))'
real_pm2() { PM2_HOME=/root/.pm2 /usr/bin/pm2 jlist 2>/dev/null | /usr/bin/node -e "$PM2LIST"; }
nginx_sum() { find /etc/nginx -type f -exec sha256sum {} + 2>/dev/null | sort | sha256sum | cut -d' ' -f1; }

# --- rahasia: dibaca ke variabel lingkungan proses, tidak pernah dicetak -------------------------------------------------
load_env() {
  set -a; . "$RS/.env"; set +a
  eval "$(/usr/bin/node -e 'const f=JSON.parse(require("fs").readFileSync(process.argv[1]));console.log("export NEXTAUTH_SECRET="+f.secrets.nextauth+" JWT_SECRET="+f.secrets.portal+" AGENT_JWT_SECRET="+f.secrets.agent)' "$FIX")"
  export MYSQL_PWD=$RS_DB_PASSWORD
}
mysqlc() { mysql -h "$RS_DB_HOST" -P "$RS_DB_PORT" -u "$RS_DB_USER" "$@"; }
dburl() { echo "$DATABASE_URL_NODE" | sed -E "s#/[A-Za-z0-9_]+(\?.*)?\$#/$1\1#"; }   # URL dengan database lain, nilai tidak dicetak
mint() { # [jam] -> token super admin di stdout (hanya di memori)
  (cd "$SRC/backend-rust/compat" && COMPAT_FIXTURES=$FIX /usr/bin/node nginx-staging/mint-token.mjs "${1:-2}")
}

# --- siklus hidup -------------------------------------------------------------------------------------------------------
db_up() {
  for pair in "rs_node_k:$DB_NODE" "rs_rust_k:$DB_RUST"; do
    local from=${pair%%:*} to=${pair##*:}
    mysqlc -e "DROP DATABASE IF EXISTS $to; CREATE DATABASE $to" || return 1
    mysqldump -h "$RS_DB_HOST" -P "$RS_DB_PORT" -u "$RS_DB_USER" --single-transaction --no-tablespaces "$from" | mysqlc "$to" || return 1
  done
}
db_down() { mysqlc -e "DROP DATABASE IF EXISTS $DB_NODE; DROP DATABASE IF EXISTS $DB_RUST" 2>/dev/null; }
redis_up() {
  mkdir -p "$R4D/redis"
  ( setsid nohup redis-server --port $RDP --bind 127.0.0.1 --save "" --appendonly no --dir "$R4D/redis" --pidfile "$R4D/redis/redis.pid" >"$R4D/redis/redis.log" 2>&1 < /dev/null & )
  for i in 1 2 3 4 5 6 7 8 9 10; do redis-cli -p $RDP ping 2>/dev/null | grep -q PONG && return 0; sleep 0.5; done; return 1
}
redis_down() { [ -f "$R4D/redis/redis.pid" ] && ps -o cmd= -p "$(cat "$R4D/redis/redis.pid")" 2>/dev/null | grep -q ":$RDP" && kill "$(cat "$R4D/redis/redis.pid")" 2>/dev/null; true; }
# node_up <redis port: $RDP | 6399 (tertutup)> <NEXTAUTH_URL>
node_up() {
  local rport=$1 url=$2
  [ "$rport" = 6379 ] && { echo "menolak: 6379 adalah Redis aplikasi"; return 2; }
  ( cd "$NODE_SRC" && DATABASE_URL=$(dburl $DB_NODE) NEXTAUTH_URL=$url RADIUS_SERVER_IP=10.9.8.7 NODE_ENV=production CRON_SECRET=$(openssl rand -hex 32) \
      REDIS_HOST=127.0.0.1 REDIS_PORT=$rport REDIS_URL=redis://127.0.0.1:$rport HOSTNAME=127.0.0.1 PORT=$NP \
      setsid nohup /usr/bin/node .next/standalone/backend/server.js >"$R4D/node.log" 2>&1 < /dev/null & echo $! > "$R4D/node.pid" )
  for i in $(seq 1 40); do curl -s -o /dev/null -m 2 "http://127.0.0.1:$NP/api/auth/session" && return 0; sleep 1; done; return 1
}
rust_up() { # <NEXTAUTH_URL> [redis port]
  local url=$1 rport=${2:-6399}
  ( DATABASE_URL=$(dburl $DB_RUST) NEXTAUTH_URL=$url RADIUS_SERVER_IP=10.9.8.7 REDIS_HOST=127.0.0.1 REDIS_PORT=$rport RUST_API_BIND=127.0.0.1:$RP \
      setsid nohup "$RUST_BIN" >"$R4D/rust.log" 2>&1 < /dev/null & echo $! > "$R4D/rust.pid" )
  for i in $(seq 1 20); do curl -fs -m 2 -o /dev/null "http://127.0.0.1:$RP/health" && return 0; sleep 1; done; return 1
}
killpid() { [ -f "$R4D/$1.pid" ] && kill "$(cat "$R4D/$1.pid")" 2>/dev/null; rm -f "$R4D/$1.pid"; sleep 0.5; }
# `node server.js` (Next standalone) starts a child `next-server` and the first process exits, so the pid file is useless.
# Stop whatever listens on the TEST port (only ever one of the test ports, never 3000/3001/3002).
kill_port() { # port
  case "$1" in 3000|3001|3002|3003|80|443|6379) echo "menolak mematikan port aplikasi $1"; return 2;; esac
  local p; for p in $(ss -ltnpH "sport = :$1" 2>/dev/null | grep -o 'pid=[0-9]*' | cut -d= -f2 | sort -u); do kill "$p" 2>/dev/null; done
  for i in 1 2 3 4 5 6 7 8 9 10; do ss -ltnH "sport = :$1" 2>/dev/null | grep -q . || return 0; sleep 0.5; done
  return 1
}
node_down() { rm -f "$R4D/node.pid"; kill_port $NP; }
rust_down() { killpid rust; }
stub_up() {
  cat > "$R4D/stub.js" <<'JS'
require('http').createServer((q, r) => { r.setHeader('content-type', 'application/json'); r.end('{"stub":"frontend"}'); }).listen(Number(process.argv[2]), '127.0.0.1');
JS
  ( setsid nohup /usr/bin/node "$R4D/stub.js" $FP >/dev/null 2>&1 < /dev/null & echo $! > "$R4D/stub.pid" )
}

# Nginx uji: situs salfanet.conf asli dengan port dipindah, dua listener (HTTPS uji dan HTTP biasa), sertifikat uji sendiri.
nginx_up() {
  mkdir -p "$R4D"/nginx/{conf,conf.d,sites,snippets,logs,temp,tls}
  [ -f "$R4D/nginx/tls/cert.pem" ] || openssl req -x509 -nodes -newkey rsa:2048 -days 2 -subj "/CN=localhost" \
      -keyout "$R4D/nginx/tls/key.pem" -out "$R4D/nginx/tls/cert.pem" >/dev/null 2>&1
  chmod 600 "$R4D/nginx/tls/key.pem"
  sed -e "s#listen 8080;#listen 127.0.0.1:$XH;\n    listen 127.0.0.1:$XS ssl;\n    ssl_certificate $R4D/nginx/tls/cert.pem;\n    ssl_certificate_key $R4D/nginx/tls/key.pem;#" \
      -e "s#127.0.0.1:3001#127.0.0.1:$NP#g" -e "s#127.0.0.1:3000#127.0.0.1:$FP#g" "$NODE_COPY/deploy/nginx/salfanet.conf" > "$R4D/nginx/sites/salfanet"
  cat > "$R4D/nginx/conf/nginx.conf" <<CONF
worker_processes 1;
pid logs/nginx.pid;
error_log logs/error.log warn;
events { worker_connections 256; }
http {
    client_body_temp_path temp/body; proxy_temp_path temp/proxy; fastcgi_temp_path temp/fastcgi; uwsgi_temp_path temp/uwsgi; scgi_temp_path temp/scgi;
    log_format up '\$request_method \$request_uri \$status \$upstream_addr \$upstream_status';
    access_log logs/access.log up;
    include $R4D/nginx/conf.d/*.conf;
    include $R4D/nginx/sites/*;
}
CONF
  $NGX -t 2>&1 | tail -1
  $NGX; sleep 1
}
nginx_down() {
  local np; np=$(cat "$R4D/nginx/logs/nginx.pid" 2>/dev/null)
  [ -n "$np" ] && ps -o cmd= -p "$np" 2>/dev/null | grep -q "$R4D/nginx" && { kill -QUIT "$np" 2>/dev/null; sleep 2; }
  true
}
# Pasang/cabut pengait lewat skrip asli deploy/rust-cutover.sh terhadap Nginx uji ini.
cut_env() {
  export APP_DIR=$R4D/app NGINX_SITE=$R4D/nginx/sites/salfanet NGINX_HTTP_CONF_DIR=$R4D/nginx/conf.d NGINX_SNIPPETS_DIR=$R4D/nginx/snippets
  export NGINX_LOG_DIR=$R4D/nginx/logs NGINX_CMD="$NGX" RUST_PORT=$RP NODE_PORT=$NP LOCAL_URL=http://127.0.0.1:$XH NGINX_BACKUP_DIR=$R4D/nginx-backups
}
cut_install() {
  mkdir -p "$R4D"/app/{deploy/nginx,backend,backend-rust/bin}
  cp "$NODE_COPY/deploy/update-lib.sh" "$SRC/deploy/rust-run.sh" "$SRC/deploy/rust-cutover.sh" "$R4D/app/deploy/"
  cp "${EXAMPLE_SRC:-$SRC/deploy/nginx/rust-areas-get.conf.example}" "$R4D/app/deploy/nginx/rust-areas-get.conf.example"
  cp "$RUST_BIN" "$R4D/app/backend-rust/bin/salfanet-api"; chmod 755 "$R4D/app/backend-rust/bin/salfanet-api"
  printf 'tag=local\nsha256=%s\n' "$(sha256sum "$RUST_BIN" | cut -d' ' -f1)" > "$R4D/app/deploy/rust-backend.version"
  : > "$R4D/app/backend/.env"
}
CUT() { bash "$R4D/app/deploy/rust-cutover.sh" "$@"; local rc=$?; sleep 1; return $rc; }
# Satu permintaan lewat Nginx uji: LAST_CODE dan LAST_UP (alamat dan status hulu dari log akses, sesudah log dikosongkan).
# Setelah `rust-cutover.sh apply`, path ini dicatat di log khusus (salfanet-areas.log: waktu|metode|status|durasi|hulu|status hulu|..),
# sebelumnya di log akses utama. LAST_UP = "<alamat hulu, ...> <status hulu, ...>" dari log yang berisi baris itu.
LOG=$R4D/nginx/logs/access.log
ALOG=$R4D/nginx/logs/salfanet-areas.log
req() { # url [curl args]
  local u=$1; shift
  : > "$LOG"; : > "$ALOG"
  LAST_CODE=$(curl -sk -o "$R4D/body.out" -m 20 -w '%{http_code}' "$@" "$u")
  sleep 0.3
  if [ -s "$ALOG" ]; then LAST_UP=$(tail -1 "$ALOG" | awk -F'|' '{print $5, $6}'); LAST_LINE=$(tail -1 "$ALOG")
  else LAST_UP=$(awk '{print $4, $5}' "$LOG" | tail -1); LAST_LINE=$(tail -1 "$LOG"); fi
}

stack_down() { nginx_down; node_down; rust_down; [ -f "$R4D/stub.pid" ] && killpid stub; redis_down; db_down; }
stack_clean_files() { rm -rf "$R4D"; }
