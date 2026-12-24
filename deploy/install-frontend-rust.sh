#!/usr/bin/env bash
# Pasang panel: frontend Next.js (repo Node, hanya sebagai frontend) + backend Rust. Tanpa backend Node.
# Dijalankan sebagai root di Ubuntu bersih yang sudah punya MySQL, Nginx, Node 22, pnpm, PM2, git, curl, openssl.
# Biner Rust diunduh otomatis dari rilis `rust-edge` (sha256 dan commit diperiksa); tidak perlu Rust di server.
#
# Wajib (lewat lingkungan; tidak ada nilai bawaan yang rahasia):
#   DATABASE_URL   mysql://user:pass@127.0.0.1:3306/namadb   (database sudah dibuat)
#   PUBLIC_URL     alamat panel, mis. http://192.168.1.10 atau https://panel.contoh.id
# FreeRADIUS ikut dipasang (lewati dengan SKIP_FREERADIUS=1).
# Opsional: SEED=1 (bawaan; isi data awal, termasuk admin bawaan), NODE_REPO_REF (bawaan = SHA di legacy-ref.txt),
#           RUST_DIR, WEB_DIR, FORCE_NGINX=1, RUST_REPO_REF (bawaan main).
# Aman dijalankan ulang: rahasia dipakai lagi, sesi tidak batal.
set -euo pipefail
: "${DATABASE_URL:?isi DATABASE_URL}" "${PUBLIC_URL:?isi PUBLIC_URL}"
RUST_DIR=${RUST_DIR:-/opt/salfanet-rust}
WEB_DIR=${WEB_DIR:-/opt/salfanet-web}
RUST_REPO_REF=${RUST_REPO_REF:-main}
NODE_REPO_REF=${NODE_REPO_REF:-}
SEED=${SEED:-1}
PRISMA_VERSION=${PRISMA_VERSION:-6.19.3}
secret() { openssl rand -hex 32; }
step() { printf '\n==> %s\n' "$*"; }
fail() { printf 'GAGAL: %s\n' "$*" >&2; exit 1; }

step "0. Pemeriksaan awal"
[ "$(id -u)" -eq 0 ] || fail "jalankan sebagai root"
for c in git curl openssl node npm pnpm pm2 nginx sha256sum flock; do command -v "$c" >/dev/null 2>&1 || fail "perintah '$c' tidak ada"; done
[ "$(node -p 'process.versions.node.split(".")[0]')" -ge 20 ] || fail "butuh Node 20+ (disarankan 22)"
# Skrip ini menghapus $WEB_DIR dan menulis konfigurasi Nginx. Jangan jalankan di server yang sudah melayani panel lain.
case "$WEB_DIR" in /|/opt|/var|/var/www|/usr|/etc|/home|/root|"") fail "WEB_DIR=$WEB_DIR tidak aman";; esac
case "$WEB_DIR" in /*/*) ;; *) fail "WEB_DIR harus path absolut minimal dua tingkat (mis. /opt/salfanet-web)";; esac
if [ -e "$WEB_DIR" ] && [ ! -f "$WEB_DIR/.salfanet-web-installed" ]; then
  fail "$WEB_DIR sudah ada dan bukan hasil skrip ini (tidak ada .salfanet-web-installed); tidak dihapus. Pilih WEB_DIR lain atau hapus manual."
fi
if [ "${FORCE_NGINX:-0}" != 1 ] && [ -d /etc/nginx/sites-enabled ]; then
  other=$(find /etc/nginx/sites-enabled -mindepth 1 -maxdepth 1 ! -name salfanet-rust ! -name default -printf '%f ' 2>/dev/null || true)
  [ -z "$other" ] || fail "Nginx sudah punya situs aktif ($other); konfigurasi ini memakai default_server di port 80 dan akan bentrok. Jalankan di server bersih, atau set FORCE_NGINX=1 setelah memeriksa sendiri."
fi
for port in 3000 3002; do
  if ss -ltn 2>/dev/null | grep -q ":$port "; then
    pm2 jlist 2>/dev/null | grep -q '"name":"salfanet-\(frontend\|rust\)"' || fail "port $port sudah dipakai proses lain (bukan panel ini); hentikan dulu atau pakai server bersih"
  fi
done
[ -d /var/www/salfanet-radius ] && echo "PERINGATAN: /var/www/salfanet-radius (panel Node lama) ada di server ini; pastikan tidak berjalan bersamaan."
[ "$(free -m | awk '/Mem:/{print $7}')" -ge 2000 ] || fail "memori tersedia < 2 GB; build Next.js bisa di-OOM-kill (tambah RAM atau swap)"
[ "$(df -m --output=avail /opt | tail -1 | tr -d ' ')" -ge 4000 ] || fail "ruang disk di /opt < 4 GB"
# Database harus terjangkau sebelum apa pun diubah (sandi tidak ditampilkan).
DB_HOSTPORT=$(printf '%s' "$DATABASE_URL" | sed -n 's#^mysql://[^@]*@\([^/?]*\).*#\1#p')
[ -n "$DB_HOSTPORT" ] || fail "DATABASE_URL harus berbentuk mysql://user:pass@host:port/nama"
timeout 5 bash -c "exec 3<>/dev/tcp/${DB_HOSTPORT%%:*}/${DB_HOSTPORT##*:}" 2>/dev/null || [ "${DB_HOSTPORT##*:}" = "$DB_HOSTPORT" ] || fail "database di $DB_HOSTPORT tidak terjangkau"

step "1. Kode backend Rust ($RUST_DIR)"
[ -d "$RUST_DIR/.git" ] || git clone -q https://github.com/s4lfanet/salfanet-radius-rust.git "$RUST_DIR"
git -C "$RUST_DIR" fetch -q --tags origin
git -C "$RUST_DIR" checkout -q --detach "origin/$RUST_REPO_REF" 2>/dev/null || git -C "$RUST_DIR" checkout -q --detach "$RUST_REPO_REF"
git -C "$RUST_DIR" remote set-url --push origin PUSH-DIBLOKIR
if [ -z "$NODE_REPO_REF" ]; then
  NODE_REPO_REF=$(tr -d '[:space:]' < "$RUST_DIR/legacy-ref.txt")
  echo "NODE_REPO_REF dari legacy-ref.txt: $NODE_REPO_REF"
fi
printf '%s' "$NODE_REPO_REF" | grep -Eq '^[0-9a-f]{40}$|^[A-Za-z0-9._/-]+$' || fail "NODE_REPO_REF tidak valid"

step "2. Skema database dan data awal (dari repo Node, hanya folder prisma)"
NODE_SRC=$(mktemp -d)
trap 'rm -rf "$NODE_SRC" "${SEEDRUN:-/nonexistent-dir}"' EXIT
git -C "$NODE_SRC" init -q
git -C "$NODE_SRC" remote add origin https://github.com/s4lfanet/salfanet-radius.git
git -C "$NODE_SRC" fetch -q --depth 1 origin "$NODE_REPO_REF" || fail "gagal mengambil repo Node pada $NODE_REPO_REF"
git -C "$NODE_SRC" checkout -q --detach FETCH_HEAD
SEEDRUN=$(mktemp -d); cp -r "$NODE_SRC/backend/prisma" "$SEEDRUN/prisma"
mkdir -p "$SEEDRUN/src"; cp -r "$NODE_SRC/backend/src/server" "$SEEDRUN/src/server"; cp -r "$NODE_SRC/backend/src/lib" "$SEEDRUN/src/lib"
( cd "$SEEDRUN" && echo '{"name":"seed","private":true}' > package.json \
  && npm i --no-audit --no-fund --silent "prisma@$PRISMA_VERSION" "@prisma/client@$PRISMA_VERSION" bcryptjs tsx typescript \
  && DATABASE_URL="$DATABASE_URL" npx prisma db push --skip-generate --schema prisma/schema.prisma \
  && DATABASE_URL="$DATABASE_URL" npx prisma generate --schema prisma/schema.prisma \
  && if [ "$SEED" = 1 ]; then DATABASE_URL="$DATABASE_URL" npx tsx prisma/seeds/seed-all.ts; fi )

step "3. Rahasia dan konfigurasi backend"
umask 077
mkdir -p "$RUST_DIR/backend"
ENVF="$RUST_DIR/backend/.env"
# Pasang ulang tidak boleh mengganti rahasia: sesi login dan token APK akan batal.
old() { sed -n "s/^$1=//p" "$ENVF" 2>/dev/null | tail -1; }
NEXTAUTH_SECRET=$(old NEXTAUTH_SECRET); NEXTAUTH_SECRET=${NEXTAUTH_SECRET:-$(secret)}
JWT_SECRET=$(old JWT_SECRET); JWT_SECRET=${JWT_SECRET:-$(secret)}
AGENT_JWT_SECRET=$(old AGENT_JWT_SECRET); AGENT_JWT_SECRET=${AGENT_JWT_SECRET:-$(secret)}
cat > "$ENVF" <<EOT2
DATABASE_URL="$DATABASE_URL"
NEXTAUTH_SECRET=$NEXTAUTH_SECRET
JWT_SECRET=$JWT_SECRET
AGENT_JWT_SECRET=$AGENT_JWT_SECRET
NEXTAUTH_URL="$PUBLIC_URL"
RUST_BACKEND_PORT=3002
SALFANET_APP_DIR=$WEB_DIR
EOT2

step "4. Biner Rust: unduh dari rilis rust-edge, verifikasi, jalankan"
ALLOW_FRESH=1 RUST_DIR="$RUST_DIR" bash "$RUST_DIR/deploy/rust-update.sh" apply

step "5. Frontend Next.js ($WEB_DIR)"
pm2 delete salfanet-frontend >/dev/null 2>&1 || true   # berhenti dulu sebelum foldernya diganti
rm -rf "$WEB_DIR"; mv "$NODE_SRC" "$WEB_DIR"; touch "$WEB_DIR/.salfanet-web-installed"
printf '%s\n' "$NODE_REPO_REF" > "$WEB_DIR/.salfanet-web-ref"
git -C "$WEB_DIR" remote set-url --push origin PUSH-DIBLOKIR
cat > "$WEB_DIR/frontend/.env" <<EOT2
TZ=Asia/Jakarta
NEXT_PUBLIC_TIMEZONE=Asia/Jakarta
NEXT_PUBLIC_APP_NAME="SALFANET RADIUS"
NODE_ENV=production
BACKEND_URL=http://127.0.0.1:3002
SERVER_API_URL=http://127.0.0.1:3002
NEXTAUTH_URL=$PUBLIC_URL
NEXTAUTH_SECRET=$NEXTAUTH_SECRET
EOT2
# Repo diambil dangkal (satu commit); pnpm dan build tidak memerlukan riwayat.
( cd "$WEB_DIR" && pnpm install --frozen-lockfile --filter ./frontend... && cd frontend && pnpm build )
STANDALONE="$WEB_DIR/frontend/.next/standalone/frontend"
[ -f "$STANDALONE/server.js" ] || fail "build frontend tidak menghasilkan $STANDALONE/server.js"
( cd "$STANDALONE" && set -a && . "$WEB_DIR/frontend/.env" && set +a && PORT=3000 HOSTNAME=127.0.0.1 pm2 start server.js --name salfanet-frontend --update-env )
pm2 save >/dev/null
# Agar panel hidup lagi setelah server restart.
systemctl is-enabled pm2-root >/dev/null 2>&1 || pm2 startup systemd -u root --hp /root >/dev/null 2>&1 || echo "peringatan: 'pm2 startup' gagal; panel tidak otomatis hidup setelah reboot (jalankan: pm2 startup lalu pm2 save)"
pm2 save >/dev/null

step "6. Nginx"
install -m644 "$RUST_DIR/deploy/nginx/salfanet-frontend-rust.conf" /etc/nginx/sites-available/salfanet-rust
ln -sf /etc/nginx/sites-available/salfanet-rust /etc/nginx/sites-enabled/salfanet-rust
# Situs bawaan Ubuntu juga memakai default_server dan membuat `nginx -t` gagal; hanya tautannya yang dilepas.
[ -L /etc/nginx/sites-enabled/default ] && rm -f /etc/nginx/sites-enabled/default
nginx -t && systemctl reload nginx

step "7. Pemeriksaan akhir"
ok=1
for i in $(seq 1 30); do curl -fsS --max-time 3 http://127.0.0.1/api/health >/dev/null 2>&1 && break; sleep 2; [ "$i" = 30 ] && ok=0; done
code=$(curl -s -o /dev/null -w '%{http_code}' --max-time 10 http://127.0.0.1/admin/login || true)
echo "GET /api/health lewat Nginx : $([ "$ok" = 1 ] && echo ok || echo 'TIDAK MENJAWAB')"
echo "GET /admin/login            : HTTP $code"
echo "Biner Rust                  : $("$RUST_DIR/backend-rust/bin/salfanet-api" --version)"
echo "Frontend (ref repo Node)    : $NODE_REPO_REF"
[ "$ok" = 1 ] && [ "$code" = 200 ] || fail "ada yang belum sehat; periksa: pm2 logs salfanet-rust / pm2 logs salfanet-frontend"

if [ "${SKIP_FREERADIUS:-0}" != 1 ]; then
  step "8. FreeRADIUS"
  RUST_DIR="$RUST_DIR" WEB_DIR="$WEB_DIR" bash "$RUST_DIR/deploy/install-freeradius.sh" auto \
    || fail "panel sudah terpasang, tetapi FreeRADIUS gagal; ulangi: bash $RUST_DIR/deploy/install-freeradius.sh"
fi
echo
echo "Selesai. Buka $PUBLIC_URL/admin/login"
[ "$SEED" = 1 ] && echo "Admin bawaan dari seed: superadmin / admin123  -> GANTI sandi segera setelah login pertama."
echo "Pembaruan berikutnya (backend + frontend): bash $RUST_DIR/deploy/update-vm.sh"
echo "Hapus pemasangan: bash $RUST_DIR/deploy/uninstall-rust.sh   (tanpa --yes hanya menampilkan)"
