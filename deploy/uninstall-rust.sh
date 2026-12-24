#!/usr/bin/env bash
# Hapus pemasangan panel Rust (hasil install-frontend-rust.sh) dari server ini.
#
#   bash /opt/salfanet-rust/deploy/uninstall-rust.sh          # hanya MENAMPILKAN apa yang akan dihapus (tidak mengubah apa pun)
#   bash /opt/salfanet-rust/deploy/uninstall-rust.sh --yes    # menghapus
#
# Dihapus : proses PM2 salfanet-rust dan salfanet-frontend; situs Nginx salfanet-rust; $WEB_DIR (+ .prev/.new/.failed);
#           $RUST_DIR (kode, biner, backend/.env berisi rahasia); status pembaruan; berkas log dan kunci pembaruan.
# TIDAK   : database (tidak pernah dihapus oleh skrip ini), paket sistem (Nginx, Node, MySQL, PM2), FreeRADIUS, MikroTik,
#           situs Nginx lain. Situs bawaan Ubuntu dikembalikan bila ada dan tidak ada situs lain.
# Pengaman: $WEB_DIR hanya dihapus bila ada .salfanet-web-installed; $RUST_DIR hanya bila berisi git clone repo ini.
# Yang dijalankan dari dalam $RUST_DIR disalin dulu ke /tmp supaya tidak menghapus dirinya sendiri di tengah jalan.
set -uo pipefail

RUST_DIR=${RUST_DIR:-/opt/salfanet-rust}
WEB_DIR=${WEB_DIR:-/opt/salfanet-web}
STATE_DIR=${STATE_DIR:-/var/lib/salfanet-rust-update}
SITE=salfanet-rust
YES=0; [ "${1:-}" = "--yes" ] && YES=1

say()  { printf '%s\n' "$*"; }
fail() { printf 'GAGAL: %s\n' "$*" >&2; exit 1; }
[ "$(id -u)" = 0 ] || fail "jalankan sebagai root"
case "$WEB_DIR" in /|/opt|/var|/var/www|/usr|/etc|/home|/root|"") fail "WEB_DIR=$WEB_DIR tidak aman";; esac
case "$RUST_DIR" in /|/opt|/var|/var/www|/usr|/etc|/home|/root|"") fail "RUST_DIR=$RUST_DIR tidak aman";; esac

if [ "$YES" = 1 ] && [ "${UNINSTALL_COPY:-0}" != 1 ] && [ "$(dirname "$(readlink -f "$0")")" = "$RUST_DIR/deploy" ]; then
  cp "$0" /tmp/salfanet-uninstall-rust.sh && UNINSTALL_COPY=1 exec bash /tmp/salfanet-uninstall-rust.sh "$@"
fi

web_ok=0; [ -f "$WEB_DIR/.salfanet-web-installed" ] && web_ok=1
rust_ok=0
if [ -d "$RUST_DIR/.git" ] && git -C "$RUST_DIR" remote get-url origin 2>/dev/null | grep -q 'salfanet-radius-rust'; then rust_ok=1; fi

say "Yang akan dihapus:"
for n in salfanet-rust salfanet-frontend; do
  if command -v pm2 >/dev/null 2>&1 && pm2 describe "$n" >/dev/null 2>&1; then say "  - proses PM2: $n"; fi
done
for f in /etc/nginx/sites-enabled/$SITE /etc/nginx/sites-available/$SITE; do [ -e "$f" ] || [ -L "$f" ] && say "  - Nginx: $f"; done
if [ "$web_ok" = 1 ]; then for d in "$WEB_DIR" "$WEB_DIR.new" "$WEB_DIR.prev" "$WEB_DIR.failed"; do [ -e "$d" ] && say "  - folder: $d"; done
elif [ -e "$WEB_DIR" ]; then say "  ! $WEB_DIR ada tetapi tanpa .salfanet-web-installed: DILEWATI (hapus manual bila yakin)"; fi
if [ "$rust_ok" = 1 ]; then say "  - folder: $RUST_DIR (termasuk backend/.env berisi rahasia)"
elif [ -e "$RUST_DIR" ]; then say "  ! $RUST_DIR bukan clone repo salfanet-radius-rust: DILEWATI"; fi
for f in "$STATE_DIR" /var/lock/salfanet-rust-update.lock /tmp/salfanet-rust-update.log; do [ -e "$f" ] && say "  - $f"; done
for f in /etc/cron.d/salfanet-freeradius /usr/local/sbin/salfanet-freeradius; do [ -e "$f" ] && say "  - $f"; done
say "Tidak disentuh: database, paket sistem, FreeRADIUS, MikroTik, situs Nginx lain."

if [ "$YES" != 1 ]; then say; say "Ini hanya tampilan. Untuk menghapus: bash $0 --yes"; exit 0; fi

say; say "Menghapus ..."
if command -v pm2 >/dev/null 2>&1; then
  pm2 delete salfanet-frontend >/dev/null 2>&1 || true
  pm2 delete salfanet-rust >/dev/null 2>&1 || true
  pm2 save >/dev/null 2>&1 || true
fi
rm -f "/etc/nginx/sites-enabled/$SITE" "/etc/nginx/sites-available/$SITE"
if [ -d /etc/nginx/sites-enabled ] && [ -z "$(ls -A /etc/nginx/sites-enabled 2>/dev/null)" ] && [ -f /etc/nginx/sites-available/default ]; then
  ln -s /etc/nginx/sites-available/default /etc/nginx/sites-enabled/default && say "situs bawaan Nginx dikembalikan"
fi
if command -v nginx >/dev/null 2>&1; then nginx -t >/dev/null 2>&1 && systemctl reload nginx 2>/dev/null || say "peringatan: nginx -t gagal; periksa konfigurasi Nginx sendiri"; fi
if [ "$web_ok" = 1 ]; then rm -rf "$WEB_DIR" "$WEB_DIR.new" "$WEB_DIR.prev" "$WEB_DIR.failed"; fi
if [ "$rust_ok" = 1 ]; then rm -rf "$RUST_DIR"; fi
rm -f /etc/cron.d/salfanet-freeradius /usr/local/sbin/salfanet-freeradius /etc/freeradius/3.0/.salfanet-rust
rm -rf "$STATE_DIR"; rm -f /var/lock/salfanet-rust-update.lock /tmp/salfanet-rust-update.log /tmp/salfanet-uninstall-rust.sh
say "Selesai. Database tidak dihapus; hapus sendiri bila tidak dipakai lagi."
