#!/usr/bin/env bash
# Pembaruan manual penuh di VM Rust: backend (biner dari rilis rust-edge) + frontend (repo Node pada SHA di legacy-ref.txt).
#
#   bash /opt/salfanet-rust/deploy/update-vm.sh            # backend lalu frontend, hanya bagian yang berubah
#   bash /opt/salfanet-rust/deploy/update-vm.sh backend    # hanya biner Rust
#   bash /opt/salfanet-rust/deploy/update-vm.sh frontend   # hanya frontend
#   bash /opt/salfanet-rust/deploy/update-vm.sh freeradius # hanya FreeRADIUS (lewati pada "all" dengan SKIP_FREERADIUS=1)
#
# Dijalankan sebagai root di VM hasil install-frontend-rust.sh. Tidak membaca atau menampilkan sandi; berkas
# frontend/.env dipakai ulang apa adanya. Frontend lama disimpan di $WEB_DIR.prev dan dipulihkan bila build baru gagal.
set -euo pipefail

RUST_DIR=${RUST_DIR:-/opt/salfanet-rust}
WEB_DIR=${WEB_DIR:-/opt/salfanet-web}
NODE_REPO=${NODE_REPO:-https://github.com/s4lfanet/salfanet-radius.git}
WHAT=${1:-all}

say()  { printf '\n== %s\n' "$*"; }
fail() { printf 'GAGAL: %s\n' "$*" >&2; exit 1; }
[ "$(id -u)" = 0 ] || fail "jalankan sebagai root"
case "$WHAT" in all|backend|frontend|freeradius) ;; *) fail "pilihan: all | backend | frontend | freeradius";; esac

freeradius_step() {
  [ "${SKIP_FREERADIUS:-0}" = 1 ] && return 0
  say "FreeRADIUS"
  RUST_DIR="$RUST_DIR" WEB_DIR="$WEB_DIR" bash "$RUST_DIR/deploy/install-freeradius.sh" auto
}

# 1. Kode di $RUST_DIR (skrip deploy dan legacy-ref.txt) mengikuti main, kecuali ada perubahan lokal.
say "Kode deploy ($RUST_DIR)"
if git -C "$RUST_DIR" diff --quiet && git -C "$RUST_DIR" diff --cached --quiet; then
  git -C "$RUST_DIR" fetch -q origin main && git -C "$RUST_DIR" checkout -q --detach origin/main
else
  echo "peringatan: ada perubahan lokal di $RUST_DIR; legacy-ref.txt dipakai apa adanya"
fi
echo "commit: $(git -C "$RUST_DIR" rev-parse --short HEAD)"

# Situs nginx dari pemasang lama belum menyajikan /uploads/ (bukti transfer). Tambahkan bila belum ada.
uploads_step() {
  local site=/etc/nginx/sites-available/salfanet-rust dir backup
  [ -f "$site" ] || return 0
  dir=$(sed -n 's/^UPLOAD_DIR=//p' "$RUST_DIR/backend/.env" 2>/dev/null | tail -1 | tr -d "\"'\r")
  dir=${dir:-/var/data/salfanet/uploads}; dir=${dir%/}/
  mkdir -p "$dir"
  grep -q 'location /uploads/' "$site" && return 0
  say "Nginx: /uploads/"
  backup=$(mktemp); cp -p "$site" "$backup"
  awk -v dir="$dir" '
    /^[[:space:]]*location \/ \{/ {
      print "    location /uploads/ {"
      print "        alias " dir ";"
      print "        access_log off;"
      print "        try_files $uri =404;"
      print "        location ~* \\.(php|js|mjs|html|htm|xhtml|svg|exe|sh|css)$ { deny all; }"
      print "        expires 30d;"
      print "        add_header X-Content-Type-Options \"nosniff\" always;"
      print "    }"
    }
    { print }
  ' "$backup" > "$site"
  if nginx -t >/dev/null 2>&1; then systemctl reload nginx; echo "/uploads/ disajikan dari $dir"
  else cp -p "$backup" "$site"; echo "peringatan: nginx -t menolak blok /uploads/; situs dikembalikan"; fi
  rm -f "$backup"
}
[ "$WHAT" = all ] || [ "$WHAT" = backend ] && uploads_step

# 2. Backend
if [ "$WHAT" = all ] || [ "$WHAT" = backend ]; then
  say "Backend Rust"
  bash "$RUST_DIR/deploy/rust-update.sh" apply
fi
# Skrip deploy kembali ke main (rust-update.sh memakai commit biner, yang bisa belum memuat skrip ini).
back_to_main() {
  if git -C "$RUST_DIR" diff --quiet && git -C "$RUST_DIR" diff --cached --quiet; then
    git -C "$RUST_DIR" checkout -q --detach origin/main || true
  fi
}
[ "$WHAT" = freeradius ] && { back_to_main; freeradius_step; echo; echo "Selesai (FreeRADIUS)."; exit 0; }
[ "$WHAT" = backend ] && { back_to_main; echo; echo "Selesai (backend)."; exit 0; }

# 3. Frontend
say "Frontend"
# rust-update.sh memindahkan checkout ke commit biner (bisa lebih lama dari main), jadi ref dibaca dari main.
want=$(git -C "$RUST_DIR" show origin/main:legacy-ref.txt 2>/dev/null | tr -d '[:space:]' || true)
[ -n "$want" ] || want=$(tr -d '[:space:]' < "$RUST_DIR/legacy-ref.txt")
printf '%s' "$want" | grep -Eq '^[0-9a-f]{40}$' || fail "legacy-ref.txt bukan SHA 40 karakter"
# Pemasangan dari versi pemasang yang lebih lama tidak menulis penanda; cukup folder frontend yang utuh.
have=""; [ -f "$WEB_DIR/.salfanet-web-ref" ] && have=$(tr -d '[:space:]' < "$WEB_DIR/.salfanet-web-ref")
[ -f "$WEB_DIR/frontend/.env" ] || fail "$WEB_DIR/frontend/.env tidak ada (bukan pemasangan frontend Rust?)"
[ -f "$WEB_DIR/frontend/.next/standalone/frontend/server.js" ] || fail "$WEB_DIR belum berisi build frontend"
back_to_main
if [ "$have" = "$want" ]; then echo "frontend sudah di ${want:0:7}; tidak ada yang dibangun"; [ "$WHAT" = all ] && freeradius_step; echo; echo "Selesai."; exit 0; fi
echo "frontend: ${have:+${have:0:7}}${have:-(tidak tercatat)} -> ${want:0:7}"

command -v pnpm >/dev/null && command -v pm2 >/dev/null || fail "pnpm dan pm2 harus terpasang"
NEW="$WEB_DIR.new"; PREV="$WEB_DIR.prev"
rm -rf "$NEW"; mkdir -p "$NEW"
trap 'rm -rf "$NEW"' EXIT
git -C "$NEW" init -q
git -C "$NEW" remote add origin "$NODE_REPO"
git -C "$NEW" fetch -q --depth 1 origin "$want" || fail "gagal mengambil repo Node pada $want"
git -C "$NEW" checkout -q --detach FETCH_HEAD
git -C "$NEW" remote set-url --push origin PUSH-DIBLOKIR
cp -p "$WEB_DIR/frontend/.env" "$NEW/frontend/.env"
touch "$NEW/.salfanet-web-installed"; printf '%s\n' "$want" > "$NEW/.salfanet-web-ref"
echo "membangun (beberapa menit) ..."
( cd "$NEW" && pnpm install --frozen-lockfile --filter ./frontend... && cd frontend && pnpm build ) || fail "build frontend gagal; yang berjalan tidak diubah"
[ -f "$NEW/frontend/.next/standalone/frontend/server.js" ] || fail "build tidak menghasilkan server.js; yang berjalan tidak diubah"

start_front() {  # $1 = folder web
  pm2 delete salfanet-frontend >/dev/null 2>&1 || true
  ( cd "$1/frontend/.next/standalone/frontend" && set -a && . "$1/frontend/.env" && set +a \
    && PORT=3000 HOSTNAME=127.0.0.1 pm2 start server.js --name salfanet-frontend --update-env >/dev/null )
}
healthy_front() {
  local i code; for i in $(seq 1 30); do
    code=$(curl -s -o /dev/null -w '%{http_code}' --max-time 5 http://127.0.0.1:3000/admin/login || true)
    [ "$code" = 200 ] && return 0; sleep 2
  done; return 1
}

pm2 delete salfanet-frontend >/dev/null 2>&1 || true
rm -rf "$PREV"; mv "$WEB_DIR" "$PREV"; mv "$NEW" "$WEB_DIR"
start_front "$WEB_DIR"
if healthy_front; then
  pm2 save >/dev/null
  echo "frontend berjalan di ${want:0:7}; versi lama disimpan di $PREV"
else
  echo "GAGAL: /admin/login tidak menjawab; memulihkan frontend lama ..."
  pm2 delete salfanet-frontend >/dev/null 2>&1 || true
  rm -rf "$WEB_DIR.failed"; mv "$WEB_DIR" "$WEB_DIR.failed"; mv "$PREV" "$WEB_DIR"
  start_front "$WEB_DIR"
  healthy_front && fail "frontend baru tidak sehat; sudah dikembalikan ke ${have:0:7} (sisa build: $WEB_DIR.failed)"
  fail "frontend baru DAN lama tidak menjawab; periksa: pm2 logs salfanet-frontend"
fi
[ "$WHAT" = all ] && freeradius_step
echo; echo "Selesai."
