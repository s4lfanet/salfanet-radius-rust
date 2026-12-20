#!/usr/bin/env bash
# Pasang panel: frontend Next.js (repo Node, hanya sebagai frontend) + backend Rust.
# Tanpa backend Node. Dijalankan sebagai root di Ubuntu yang sudah punya
# MySQL, Redis (opsional), Nginx, Node 22, pnpm, PM2 dan toolchain Rust.
#
# Wajib diisi lewat lingkungan (tidak ada nilai bawaan yang rahasia):
#   DATABASE_URL   mysql://user:pass@127.0.0.1:3306/namadb  (DB sudah dibuat, kosong)
#   PUBLIC_URL     alamat panel, mis. http://panel.contoh.id
# Opsional: RUST_TAG (bawaan rust-v0.1.1), NODE_REPO_REF (bawaan master), SEED=1.
set -euo pipefail
: "${DATABASE_URL:?isi DATABASE_URL}" "${PUBLIC_URL:?isi PUBLIC_URL}"
RUST_DIR=${RUST_DIR:-/opt/salfanet-rust}
WEB_DIR=${WEB_DIR:-/opt/salfanet-web}
RUST_TAG=${RUST_TAG:-rust-v0.1.1}
NODE_REPO_REF=${NODE_REPO_REF:-}   # kosong = SHA di legacy-ref.txt (diisi setelah langkah 1); isi 'master' hanya bila sengaja
SEED=${SEED:-1}
PRISMA_VERSION=${PRISMA_VERSION:-6.19.3}
secret() { openssl rand -hex 32; }

# Pengaman: skrip ini menghapus $WEB_DIR dan menulis konfigurasi Nginx. Jangan jalankan di server yang sudah melayani panel Node.
case "$WEB_DIR" in /|/opt|/var|/var/www|/usr|/etc|/home|/root|"") echo "WEB_DIR=$WEB_DIR tidak aman"; exit 1;; esac
case "$WEB_DIR" in /*/*) ;; *) echo "WEB_DIR harus path absolut minimal dua tingkat (mis. /opt/salfanet-web)"; exit 1;; esac
if [ -e "$WEB_DIR" ] && [ ! -f "$WEB_DIR/.salfanet-web-installed" ]; then
  echo "$WEB_DIR sudah ada dan bukan hasil skrip ini (tidak ada .salfanet-web-installed); tidak dihapus. Pilih WEB_DIR lain atau hapus manual."; exit 1
fi
if [ "${FORCE_NGINX:-0}" != 1 ] && [ -d /etc/nginx/sites-enabled ]; then
  other=$(find /etc/nginx/sites-enabled -mindepth 1 -maxdepth 1 ! -name salfanet-rust ! -name default -printf '%f ' 2>/dev/null)
  if [ -n "$other" ]; then
    echo "Nginx sudah punya situs aktif ($other). Konfigurasi ini memakai default_server di port 80 dan akan bentrok (server ganda)."
    echo "Jalankan di server bersih, atau set FORCE_NGINX=1 setelah memeriksa sendiri."; exit 1
  fi
fi

[ "$(free -m | awk '/Mem:/{print $7}')" -ge 2000 ] || { echo "Memori tersedia < 2 GB; build Next.js bisa di-OOM-kill"; exit 1; }

# 1. Backend Rust (biner dari rilis atau dibangun dari sumber; lihat deploy/rust-backend.version)
[ -d "$RUST_DIR/.git" ] || git clone -q https://github.com/s4lfanet/salfanet-radius-rust.git "$RUST_DIR"
git -C "$RUST_DIR" fetch -q --tags origin
git -C "$RUST_DIR" checkout -q --detach "$RUST_TAG"
git -C "$RUST_DIR" remote set-url --push origin PUSH-DIBLOKIR
if [ -z "$NODE_REPO_REF" ]; then
  NODE_REPO_REF=$(tr -d '[:space:]' < "$RUST_DIR/legacy-ref.txt")
  echo "NODE_REPO_REF dari legacy-ref.txt: $NODE_REPO_REF"
fi
[ -x "$RUST_DIR/backend-rust/bin/salfanet-api" ] || {
  echo "Taruh biner di $RUST_DIR/backend-rust/bin/salfanet-api (rilis terverifikasi atau cargo build --release --locked -p salfanet-api --target x86_64-unknown-linux-musl)"; exit 1; }

# 2. Skema + seed dari repo Node (hanya folder prisma dan sebagian src/server)
NODE_SRC=$(mktemp -d)
git clone -q https://github.com/s4lfanet/salfanet-radius.git "$NODE_SRC"
git -C "$NODE_SRC" checkout -q --detach "$NODE_REPO_REF"
SEEDRUN=$(mktemp -d); cp -r "$NODE_SRC/backend/prisma" "$SEEDRUN/prisma"
mkdir -p "$SEEDRUN/src"; cp -r "$NODE_SRC/backend/src/server" "$SEEDRUN/src/server"; cp -r "$NODE_SRC/backend/src/lib" "$SEEDRUN/src/lib"
( cd "$SEEDRUN" && echo '{"name":"seed","private":true}' > package.json \
  && npm i --no-audit --no-fund --silent "prisma@$PRISMA_VERSION" "@prisma/client@$PRISMA_VERSION" bcryptjs tsx typescript \
  && DATABASE_URL="$DATABASE_URL" npx prisma db push --skip-generate --schema prisma/schema.prisma \
  && DATABASE_URL="$DATABASE_URL" npx prisma generate --schema prisma/schema.prisma \
  && if [ "$SEED" = 1 ]; then DATABASE_URL="$DATABASE_URL" npx tsx prisma/seeds/seed-all.ts; fi )

# 3. Rahasia: satu NEXTAUTH_SECRET dipakai frontend DAN Rust (Rust membaca cookie sesi NextAuth)
umask 077
# Pasang ulang tidak boleh mengganti rahasia: sesi yang ada akan tidak berlaku.
OLD_SECRET=$(sed -n 's/^NEXTAUTH_SECRET=//p' "$RUST_DIR/backend/.env" 2>/dev/null | tail -1)
NEXTAUTH_SECRET=${OLD_SECRET:-$(secret)}
mkdir -p "$RUST_DIR/backend"
cat > "$RUST_DIR/backend/.env" <<EOT
DATABASE_URL="$DATABASE_URL"
NEXTAUTH_SECRET=$NEXTAUTH_SECRET
JWT_SECRET=$(secret)
AGENT_JWT_SECRET=$(secret)
NEXTAUTH_URL="$PUBLIC_URL"
RUST_BACKEND_PORT=3002
SALFANET_APP_DIR=$WEB_DIR
EOT

# 4. Frontend (Next.js standalone), dibangun dari akar workspace
rm -rf "$WEB_DIR"; mv "$NODE_SRC" "$WEB_DIR"; touch "$WEB_DIR/.salfanet-web-installed"; git -C "$WEB_DIR" remote set-url --push origin PUSH-DIBLOKIR
cat > "$WEB_DIR/frontend/.env" <<EOT
TZ=Asia/Jakarta
NEXT_PUBLIC_TIMEZONE=Asia/Jakarta
NEXT_PUBLIC_APP_NAME="SALFANET RADIUS"
NODE_ENV=production
BACKEND_URL=http://127.0.0.1:3002
SERVER_API_URL=http://127.0.0.1:3002
NEXTAUTH_URL=$PUBLIC_URL
NEXTAUTH_SECRET=$NEXTAUTH_SECRET
EOT
( cd "$WEB_DIR" && pnpm install --frozen-lockfile --filter ./frontend... && cd frontend && pnpm build )

# 5. PM2 + Nginx
APP_DIR="$RUST_DIR" pm2 start "$RUST_DIR/deploy/ecosystem.rust.config.js" --only salfanet-rust
( cd "$WEB_DIR/frontend/.next/standalone/frontend" && set -a && . .env && set +a \
  && PORT=3000 HOSTNAME=127.0.0.1 pm2 start server.js --name salfanet-frontend --update-env )
pm2 save
install -m644 "$RUST_DIR/deploy/nginx/salfanet-frontend-rust.conf" /etc/nginx/sites-available/salfanet-rust
ln -sf /etc/nginx/sites-available/salfanet-rust /etc/nginx/sites-enabled/salfanet-rust
nginx -t && systemctl reload nginx
echo "Selesai. Buka $PUBLIC_URL/admin/login"
