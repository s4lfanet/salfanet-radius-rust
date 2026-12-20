#!/usr/bin/env bash
# Perbarui backend Rust di server dari build terbaru branch main (rilis bergulir `rust-edge`, dibuat CI).
#
#   bash deploy/rust-update.sh check      cek apakah ada build yang lebih baru (exit 0 = terbaru, 10 = ada pembaruan, 2 = error)
#   bash deploy/rust-update.sh apply      pasang build terbaru: unduh, verifikasi, ganti biner, restart, tes /health, rollback bila gagal
#   bash deploy/rust-update.sh rollback   kembalikan biner sebelumnya
#   bash deploy/rust-update.sh status     versi terpasang, versi tersedia, status PM2
#
# Dijalankan sebagai user yang menjalankan PM2 (biasanya root). Tidak menyentuh frontend, database, Nginx, FreeRADIUS
# atau MikroTik. Tidak memakai kata sandi atau token: hanya mengunduh berkas publik dari GitHub dan memeriksa sha256
# serta commit yang tertulis di `--version`. Nilai di backend/.env tidak dibaca selain RUST_BACKEND_PORT.
#
# Untuk uji: RUST_EDGE_BASE (alamat unduhan, bisa file://), PM2_BIN, RUST_DIR, LOCK_FILE, STATE_DIR.
set -euo pipefail

REPO=${RUST_REPO:-s4lfanet/salfanet-radius-rust}
BASE=${RUST_EDGE_BASE:-https://github.com/$REPO/releases/download/rust-edge}
RUST_DIR=${RUST_DIR:-/opt/salfanet-rust}
BIN="$RUST_DIR/backend-rust/bin/salfanet-api"
PM2_BIN=${PM2_BIN:-pm2}
PM2_NAME=${PM2_NAME:-salfanet-rust}
STATE_DIR=${STATE_DIR:-/var/lib/salfanet-rust-update}
LOCK_FILE=${LOCK_FILE:-/var/lock/salfanet-rust-update.lock}
HEALTH_WAIT=${HEALTH_WAIT:-40}
ASSET=salfanet-api-x86_64-linux-musl

say() { printf '%s\n' "$*"; }
die() { printf 'GAGAL: %s\n' "$*" >&2; exit 2; }
is_sha() { printf '%s' "$1" | grep -Eq '^[0-9a-f]{40}$'; }

port() {
  local p=""
  [ -f "$RUST_DIR/backend/.env" ] && p=$(sed -n 's/^RUST_BACKEND_PORT=//p' "$RUST_DIR/backend/.env" | tail -1 | tr -d '"' | tr -d "'" | tr -d '\r')
  printf '%s' "${p:-3002}"
}
bin_sha() {  # commit di --version: "salfanet-api 0.1.1 (<sha>)"
  [ -x "$1" ] || return 1
  "$1" --version 2>/dev/null | sed -n 's/.*(\([0-9a-f]\{7,40\}\)).*/\1/p' | head -1
}
available_sha() {
  local s; s=$(curl -fsSL --max-time 20 "$BASE/edge-sha.txt" 2>/dev/null | tr -d ' \r\n') || return 1
  is_sha "$s" || return 1
  printf '%s' "$s"
}
healthy() {
  local i; for i in $(seq 1 "$HEALTH_WAIT"); do
    curl -fsS --max-time 2 "http://127.0.0.1:$(port)/health" >/dev/null 2>&1 && return 0
    sleep 1
  done
  return 1
}
# 9>&- : proses yang dimulai PM2 tidak boleh mewarisi kunci pembaruan (kalau tidak, kunci tertahan selamanya)
restart() { APP_DIR="$RUST_DIR" "$PM2_BIN" restart "$PM2_NAME" --update-env >/dev/null 2>&1 9>&- || APP_DIR="$RUST_DIR" "$PM2_BIN" start "$RUST_DIR/deploy/ecosystem.rust.config.js" --only "$PM2_NAME" >/dev/null 2>&1 9>&-; }
write_state() {  # $1 = phase, $2 = pesan
  mkdir -p "$STATE_DIR"
  printf '{"phase":"%s","message":"%s","updatedAt":"%s"}\n' "$1" "$2" "$(date -u +%Y-%m-%dT%H:%M:%SZ)" > "$STATE_DIR/status.json.tmp"
  mv "$STATE_DIR/status.json.tmp" "$STATE_DIR/status.json"
}

cmd_check() {
  local cur avail
  cur=$(bin_sha "$BIN") || die "biner belum terpasang di $BIN"
  avail=$(available_sha) || die "tidak bisa membaca $BASE/edge-sha.txt (belum ada build, atau tidak ada internet)"
  say "terpasang: $cur"; say "tersedia:  ${avail:0:7}"
  case "$avail" in "$cur"*) say "sudah terbaru"; return 0;; esac
  say "ADA PEMBARUAN"; return 10
}

cmd_status() {
  local cur avail
  cur=$(bin_sha "$BIN" || echo "(belum terpasang)")
  avail=$(available_sha || echo "(tidak terbaca)")
  say "terpasang: $cur"; say "tersedia:  ${avail:0:7}"
  [ -f "$BIN.prev" ] && say "sebelumnya: $(bin_sha "$BIN.prev")" || say "sebelumnya: (tidak ada)"
  "$PM2_BIN" describe "$PM2_NAME" >/dev/null 2>&1 && say "pm2: terdaftar" || say "pm2: tidak terdaftar"
  healthy_once=$(curl -fsS --max-time 3 "http://127.0.0.1:$(port)/health" >/dev/null 2>&1 && echo ok || echo "tidak menjawab")
  say "health: $healthy_once"
  [ -f "$STATE_DIR/status.json" ] && say "status terakhir: $(cat "$STATE_DIR/status.json")" || true
}

cmd_rollback() {
  [ -f "$BIN.prev" ] || die "tidak ada biner sebelumnya ($BIN.prev)"
  cp -p "$BIN" "$BIN.failed" 2>/dev/null || true
  install -m755 "$BIN.prev" "$BIN.rb" && mv -f "$BIN.rb" "$BIN"
  restart
  healthy || { write_state failed "rollback: health tidak menjawab"; die "setelah rollback, /health tidak menjawab"; }
  write_state rolled-back "kembali ke $(bin_sha "$BIN")"
  say "rollback selesai: $(bin_sha "$BIN")"
}

cmd_apply() {
  command -v curl >/dev/null || die "curl tidak ada"
  local cur avail prev_head got fresh=0
  if [ -x "$BIN" ]; then cur=$(bin_sha "$BIN")
  elif [ "${ALLOW_FRESH:-0}" = 1 ]; then fresh=1; cur="belum-ada"; mkdir -p "$(dirname "$BIN")"   # dipakai pemasang
  else die "biner belum terpasang di $BIN (jalankan pemasang dulu)"; fi
  avail=$(available_sha) || die "tidak bisa membaca $BASE/edge-sha.txt"
  case "$avail" in "$cur"*) say "sudah terbaru ($cur)"; write_state done "sudah terbaru ($cur)"; return 0;; esac

  tmp=$(mktemp -d); trap 'rm -rf "${tmp:-/nonexistent-dir}"' EXIT
  # Saat CI membangun ulang rilis rust-edge, file lama hilang beberapa menit (404). Coba lagi dengan sabar,
  # dan baca ulang edge-sha.txt tiap putaran supaya biner dan .sha256 berasal dari build yang sama.
  tries=${DOWNLOAD_TRIES:-8}; wait_s=${DOWNLOAD_WAIT:-30}; n=0; got=0
  while [ "$n" -lt "$tries" ]; do
    n=$((n+1))
    write_state running "mengunduh ${avail:0:7}"
    say "mengunduh build ${avail:0:7} (percobaan $n/$tries) ..."
    if curl -fsSL --max-time 300 -o "$tmp/$ASSET" "$BASE/$ASSET" \
       && curl -fsSL --max-time 30 -o "$tmp/$ASSET.sha256" "$BASE/$ASSET.sha256"; then got=1; break; fi
    [ "$n" -lt "$tries" ] || break
    write_state running "build sedang diperbarui di GitHub, mencoba lagi ($n/$tries)"
    say "belum tersedia (mungkin build sedang diperbarui); menunggu ${wait_s} detik"
    sleep "$wait_s"
    avail=$(available_sha) || true; [ -n "$avail" ] || avail="$cur"
  done
  if [ "$got" != 1 ]; then
    write_state failed "build di GitHub sedang diperbarui atau tidak terjangkau; coba lagi beberapa menit lagi"
    die "unduhan gagal setelah $tries percobaan; coba lagi beberapa menit lagi"
  fi
  ( cd "$tmp" && sha256sum -c "$ASSET.sha256" >/dev/null 2>&1 ) || { write_state failed "sha256 tidak cocok"; die "sha256 tidak cocok; tidak dipasang"; }
  chmod 755 "$tmp/$ASSET"
  got=$(bin_sha "$tmp/$ASSET" || true)
  case "$avail" in "$got"*) ;; *) write_state failed "commit di --version ($got) beda dengan edge-sha"; die "commit di --version ($got) beda dengan edge-sha (${avail:0:7}); build belum selesai diunggah, coba lagi sebentar";; esac

  write_state running "mengganti biner"
  prev_head=""
  if [ -d "$RUST_DIR/.git" ]; then
    prev_head=$(git -C "$RUST_DIR" rev-parse HEAD 2>/dev/null || true)
    if git -C "$RUST_DIR" diff --quiet && git -C "$RUST_DIR" diff --cached --quiet; then
      git -C "$RUST_DIR" fetch -q origin main 2>/dev/null && git -C "$RUST_DIR" checkout -q --detach "$avail" 2>/dev/null \
        || say "peringatan: berkas deploy/ tidak diperbarui (git fetch/checkout gagal); biner tetap dipasang"
    else
      say "peringatan: ada perubahan lokal di $RUST_DIR; berkas deploy/ tidak diperbarui"
    fi
  fi

  [ "$fresh" = 1 ] || cp -p "$BIN" "$BIN.prev"
  install -m755 "$tmp/$ASSET" "$BIN.new" && mv -f "$BIN.new" "$BIN"
  restart
  if healthy; then
    write_state done "terpasang ${avail:0:7} (sebelumnya ${cur:0:7})"
    say "BERHASIL: ${cur:0:7} -> ${avail:0:7}; /health menjawab"
    return 0
  fi
  if [ "$fresh" = 1 ]; then write_state failed "pemasangan baru: /health tidak menjawab"; die "/health tidak menjawab setelah pemasangan baru; periksa: pm2 logs $PM2_NAME"; fi
  say "GAGAL: /health tidak menjawab dalam ${HEALTH_WAIT}s; rollback ke ${cur:0:7} ..."
  install -m755 "$BIN.prev" "$BIN.rb" && mv -f "$BIN.rb" "$BIN"
  [ -n "$prev_head" ] && git -C "$RUST_DIR" checkout -q --detach "$prev_head" 2>/dev/null || true
  restart
  if healthy; then write_state failed "build ${avail:0:7} tidak sehat; dikembalikan ke ${cur:0:7}"; die "build baru tidak sehat; sudah dikembalikan ke ${cur:0:7}"; fi
  write_state failed "build baru dan rollback tidak sehat"; die "build baru DAN rollback tidak menjawab /health; periksa: pm2 logs $PM2_NAME"
}

mkdir -p "$(dirname "$LOCK_FILE")" 2>/dev/null || true
case "${1:-}" in
  check)    cmd_check ;;
  status)   cmd_status ;;
  apply|rollback)
    exec 9>"$LOCK_FILE"; flock -n 9 || die "pembaruan lain sedang berjalan"
    "cmd_$1" ;;
  *) echo "pakai: $0 check|apply|rollback|status" >&2; exit 2 ;;
esac
