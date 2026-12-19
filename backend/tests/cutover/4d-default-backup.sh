#!/bin/bash
# Tahap 4D (d, bagian jalur bawaan): rust-cutover.sh TANPA NGINX_BACKUP_DIR memakai /var/backups/salfanet-nginx.
# Di VM dev folder itu sudah dipakai skrip perbaikan Nginx aplikasi, jadi di sini folder itu DITUTUPI dengan bind mount di
# namespace mount terpisah (`unshare -m`): semua penulisan jatuh ke folder sementara, folder asli tidak tersentuh dan
# isinya dibuktikan sama sebelum dan sesudah. Namespace hilang saat skrip selesai.
#   RUST_BIN=/path/salfanet-api bash 4d-default-backup.sh        (hanya VM dev, sebagai root)
HERE=$(cd "$(dirname "$0")" && pwd)
DEFAULT_DIR=/var/backups/salfanet-nginx
if [ -z "${INSIDE_NS:-}" ]; then
  : "${RUST_BIN:?RUST_BIN}"
  before=$(ls -la --time-style=+%s "$DEFAULT_DIR" 2>/dev/null | sha256sum | cut -c1-16; stat -c '%a %U' "$DEFAULT_DIR" 2>/dev/null)
  TMPD=$(mktemp -d /var/tmp/default-backup-ns.XXXXXX)
  INSIDE_NS=1 TMPD=$TMPD unshare -m --propagation private bash -c 'mount --bind "$TMPD" '"$DEFAULT_DIR"' && exec bash "$0" "$@"' "$0" "$@"
  rc=$?
  after=$(ls -la --time-style=+%s "$DEFAULT_DIR" 2>/dev/null | sha256sum | cut -c1-16; stat -c '%a %U' "$DEFAULT_DIR" 2>/dev/null)
  rm -rf "$TMPD"
  echo "folder asli $DEFAULT_DIR sebelum: $(echo $before)  sesudah: $(echo $after)"
  [ "$before" = "$after" ] && echo "ok   folder asli tidak berubah (daftar isi dan mode sama)" || { echo "FAIL folder asli berubah"; rc=1; }
  exit $rc
fi

# --- di dalam namespace ---
# shellcheck disable=SC1091
source "$HERE/cutover-scenarios.sh" local "$(sha256sum "$RUST_BIN" | cut -d' ' -f1)"
OUT=${OUT:-/opt/rust-staging/results-4d-v2}; mkdir -p "$OUT"
exec > >(tee "$OUT/4d-d-default-backup.out") 2>&1
unset NGINX_BACKUP_DIR            # inilah intinya: jalur bawaan skrip
BK=$DEFAULT_DIR
say "isi $BK di dalam namespace sebelum: $(ls -A "$BK" | wc -l) berkas (folder sementara, bukan yang asli)"
say "mount: $(findmnt -n -o TARGET,SOURCE "$BK" | tr -s ' ')"
[ -d "$ROOT" ] && { stop_all >/dev/null 2>&1; rm -rf "$ROOT"; }
REAL_PM2=$(real_pm2); REAL_NGX_SUM=$(nginx_sum)
start_all
TOKEN=$(cd "$SRC/backend-rust/compat" && COMPAT_FIXTURES=/opt/rust-staging/fixtures_k.json /usr/bin/node nginx-staging/mint-token.mjs 1)
COOKIE="cookie: next-auth.session-token=$TOKEN"
ORIG=$(sha "$SITE")
for r in 1 2 3 4 5 6 7; do
  echo PASANG | CUT apply > "$ROOT/apply.out" 2>&1; sleep 1
  via GET /api/pppoe/areas 200 $RP "r$r apply: GET ke Rust" -H "$COOKIE"
  CUT rollback > "$ROOT/rb.out" 2>&1
  check "r$r rollback: situs sama persis dengan asli" test "$(sha "$SITE")" = "$ORIG"
done
grep -h 'Cadangan situs' "$ROOT/apply.out" "$ROOT/rb.out" | sed 's/^/     /'
ls -la --time-style=+%F "$BK" | sed 's/^/     /'
check "folder bawaan dibuat dengan mode 700" test "$(stat -c %a "$BK")" = 700
check "ada cadangan di jalur bawaan, nama salfanet.cutover-4c.<waktu>.<apply|rollback>" bash -c "ls -1 '$BK' | grep -Eq '^salfanet\.cutover-4c\.[0-9]{8}-[0-9]{6}\.(apply|rollback)'"
check "hanya 5 yang terbaru disimpan (bawaan NGINX_BACKUP_KEEP=5) setelah 14 cadangan" test "$(ls -1 "$BK" | wc -l)" = 5
check "tidak ada salinan situs di folder Nginx uji (.bak-4c-*, .cutover-4c.*)" test "$(find "$ROOT/nginx" -type f \( -name '*.bak-4c-*' -o -name '*.cutover-4c.*' \) | wc -l)" = 0
check "PM2 aplikasi tidak berubah" test "$(real_pm2)" = "$REAL_PM2"
check "/etc/nginx tidak berubah" test "$(nginx_sum)" = "$REAL_NGX_SUM"
stop_all
say "lulus: $PASS  gagal: $FAIL"
[ "$FAIL" -eq 0 ]
