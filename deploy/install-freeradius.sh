#!/usr/bin/env bash
# Pasang FreeRADIUS di server panel Rust (hasil install-frontend-rust.sh). Konfigurasinya sama dengan panel Node
# (backend/freeradius-config di repo Node), kecuali modul rest memanggil backend Rust di mesin ini.
#
#   bash /opt/salfanet-rust/deploy/install-freeradius.sh          # pasang atau perbarui
#   bash /opt/salfanet-rust/deploy/install-freeradius.sh nas      # tulis ulang daftar router (NAS) saja
#   bash /opt/salfanet-rust/deploy/install-freeradius.sh auto     # dipakai update-vm.sh: pasang penuh hanya bila ada yang berubah
#
# Daftar router diperiksa otomatis tiap menit (/etc/cron.d/salfanet-freeradius); FreeRADIUS hanya di-restart bila berubah.
#
# Dijalankan sebagai root. Konfigurasi lama dicadangkan lebih dulu dan dipulihkan bila yang baru ditolak.
# Tidak menampilkan sandi. Menolak berjalan di server panel Node.
set -euo pipefail

RUST_DIR=${RUST_DIR:-/opt/salfanet-rust}
WEB_DIR=${WEB_DIR:-/opt/salfanet-web}
NODE_DIR=${NODE_DIR:-/var/www/salfanet-radius}
FR=${FR_DIR:-/etc/freeradius/3.0}
WHAT=${1:-all}

say()  { printf '\n== %s\n' "$*"; }
fail() { printf 'GAGAL: %s\n' "$*" >&2; exit 1; }
[ "$(id -u)" = 0 ] || fail "jalankan sebagai root"
case "$WHAT" in all|nas|auto) ;; *) fail "pilihan: all | nas | auto";; esac
if [ "$WHAT" = auto ] && [ -d "$NODE_DIR" ]; then echo "$NODE_DIR ada (server panel Node); FreeRADIUS tidak diubah"; exit 0; fi
[ ! -d "$NODE_DIR" ] || fail "$NODE_DIR ada: ini server panel Node, FreeRADIUS-nya tidak boleh diubah oleh skrip ini"
ENVF="$RUST_DIR/backend/.env"
SRC="$WEB_DIR/backend/freeradius-config"
[ -f "$ENVF" ] || fail "$ENVF tidak ada"

value() { sed -n "s/^$1=//p" "$ENVF" | tail -1 | tr -d "\"'\r"; }
DATABASE_URL=$(value DATABASE_URL)
PORT=$(value RUST_BACKEND_PORT); PORT=${PORT:-3002}
[ -n "$DATABASE_URL" ] || fail "DATABASE_URL kosong di $ENVF"
export DATABASE_URL

MARK="$FR/.salfanet-rust"
HELPER=${HELPER:-/usr/local/sbin/salfanet-freeradius}
CRON=${CRON:-/etc/cron.d/salfanet-freeradius}
# Sidik jari skrip, sumber konfigurasi, dan port: berubah berarti konfigurasi harus dipasang ulang.
fingerprint() {
  { cat "$0"; find "$SRC" -type f -print0 | LC_ALL=C sort -z | xargs -0 cat; echo "$PORT $DATABASE_URL"; } | sha256sum | cut -d' ' -f1
}
if [ "$WHAT" = auto ]; then
  if [ -f "$MARK" ] && [ "$(cat "$MARK")" = "$(fingerprint)" ]; then WHAT=nas; else WHAT=all; fi
fi

# Menjalankan kueri dengan klien mysql; sandi lewat lingkungan, bukan argumen.
query() {
  python3 -I - "$1" <<'PY'
import os, subprocess, sys
from urllib.parse import urlsplit, unquote
u = urlsplit(os.environ["DATABASE_URL"])
env = dict(os.environ, MYSQL_PWD=unquote(u.password or ""))
sys.exit(subprocess.run(["mysql", "-N", "-B", "-h", u.hostname, "-P", str(u.port or 3306), "-u", unquote(u.username or ""),
                         u.path.lstrip("/"), "-e", sys.argv[1]], env=env).returncode)
PY
}

# Router aktif dari tabel nas menjadi daftar client FreeRADIUS.
write_nas() {
  local rows
  rows=$(query "SELECT nasname, secret, shortname FROM nas WHERE isActive = 1") || fail "tabel nas tidak terbaca"
  mkdir -p "$FR/clients.d"
  ROWS="$rows" OUT="$FR/clients.d/nas-from-db.conf" python3 -I - <<'PY'
import ipaddress, os, re
seen, blocks, skipped = set(), ["# Dibuat oleh deploy/install-freeradius.sh; jangan disunting."], 0
for line in os.environ["ROWS"].splitlines():
    address, secret, name = (line.split("\t") + ["", ""])[:3]
    try:
        ipaddress.ip_network(address, strict=False)
    except ValueError:
        skipped += 1
        continue
    if address in seen or not secret:
        skipped += 1
        continue
    seen.add(address)
    quoted = secret.replace("\\", "\\\\").replace('"', '\\"')
    short = re.sub(r"[^A-Za-z0-9_-]", "_", name) or "nas"
    blocks.append(f'client nas_{len(seen)} {{\n    ipaddr = {address}\n    secret = "{quoted}"\n'
                  f'    shortname = {short}\n    nas_type = other\n    require_message_authenticator = no\n}}')
fd = os.open(os.environ["OUT"], os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o640)
with os.fdopen(fd, "w") as f:
    f.write("\n\n".join(blocks) + "\n")
print(f"router ditulis: {len(seen)}; dilewati (alamat ganda, bukan IP, atau tanpa secret): {skipped}")
PY
  chown freerad:freerad "$FR/clients.d/nas-from-db.conf"
}

restart() {
  systemctl enable freeradius >/dev/null 2>&1 || true
  systemctl restart freeradius && sleep 2 && systemctl is-active --quiet freeradius
}

if [ "$WHAT" = nas ]; then
  [ -d "$FR" ] || fail "FreeRADIUS belum dipasang"
  LIST="$FR/clients.d/nas-from-db.conf"
  OLD=$(mktemp); trap 'rm -f "$OLD"' EXIT
  [ -f "$LIST" ] && cp -p "$LIST" "$OLD"
  write_nas
  if cmp -s "$OLD" "$LIST"; then echo "daftar router tidak berubah"; exit 0; fi
  if ! freeradius -XC >/dev/null 2>&1; then
    if [ -s "$OLD" ]; then cp -p "$OLD" "$LIST"; else rm -f "$LIST"; fi
    fail "konfigurasi ditolak; daftar router lama dipakai lagi (periksa: freeradius -XC)"
  fi
  restart || fail "FreeRADIUS tidak hidup; periksa: journalctl -u freeradius -n 40"
  echo "Selesai."; exit 0
fi

[ -f "$SRC/mods-available/rest" ] || fail "$SRC tidak lengkap (frontend belum dipasang oleh install-frontend-rust.sh?)"

say "1. Paket"
export DEBIAN_FRONTEND=noninteractive
command -v mysql >/dev/null || apt-get install -y -q default-mysql-client >/dev/null || fail "klien mysql tidak bisa dipasang"
apt-get install -y -q freeradius freeradius-mysql freeradius-rest freeradius-utils >/dev/null \
  || { apt-get update -q >/dev/null && apt-get install -y -q freeradius freeradius-mysql freeradius-rest freeradius-utils >/dev/null; } \
  || fail "pemasangan paket gagal"
[ -f "$FR/radiusd.conf" ] || fail "$FR/radiusd.conf tidak ada"

say "2. Cadangan konfigurasi lama"
BACKUP="/root/freeradius-sebelum-$(date +%Y%m%d-%H%M%S).tar.gz"
( umask 077; tar -czf "$BACKUP" -C "$FR" . )
echo "$BACKUP"
restore() { rm -rf "${FR:?}"/*; tar -xzf "$BACKUP" -C "$FR"; systemctl restart freeradius >/dev/null 2>&1 || true; }
DONE=0
trap '[ "$DONE" = 1 ] || { echo "memulihkan konfigurasi lama ..." >&2; restore; }' EXIT

say "3. Konfigurasi"
for f in clients.conf policy.d/filter sites-available/default sites-available/coa mods-available/mschap; do
  [ -f "$SRC/$f" ] && install -m 640 "$SRC/$f" "$FR/$f"
done
SITE="$SRC/sites-enabled/default"; [ -f "$SITE" ] || SITE="$SRC/sites-available/default"
rm -f "$FR/sites-enabled/default"; install -m 640 "$SITE" "$FR/sites-enabled/default"
rm -f "$FR/mods-enabled/sql" "$FR/mods-enabled/rest" "$FR/sites-enabled/coa"
SRC="$SRC" FR="$FR" PORT="$PORT" python3 -I - <<'PY'
import os, re
from urllib.parse import urlsplit, unquote
src, fr, port = os.environ["SRC"], os.environ["FR"], os.environ["PORT"]
u = urlsplit(os.environ["DATABASE_URL"])
quote = lambda s: '"' + s.replace("\\", "\\\\").replace('"', '\\"') + '"'

def read(path):
    with open(path, encoding="utf-8-sig") as f:
        return f.read().replace("\r\n", "\n")

def write(path, text):
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o640)
    with os.fdopen(fd, "w") as f:
        f.write(text)

sql = read(f"{src}/mods-available/sql")
for key, text in (("server", quote(u.hostname)), ("port", str(u.port or 3306)), ("login", quote(unquote(u.username or ""))),
                  ("password", quote(unquote(u.password or ""))), ("radius_db", quote(u.path.lstrip("/")))):
    sql, n = re.subn(rf"(?m)^(\s*){key}\s*=.*$", lambda m: f"{m[1]}{key} = {text}", sql, count=1)
    if n != 1:
        raise SystemExit(f"baris '{key}' tidak ditemukan di mods-available/sql")
write(f"{fr}/mods-available/sql", sql)

# 127.0.0.1, bukan localhost: backend Rust hanya mendengar di IPv4.
rest, n = re.subn(r"(?m)^(\s*)connect_uri\s*=.*$", lambda m: f'{m[1]}connect_uri = "http://127.0.0.1:{port}"',
                  read(f"{src}/mods-available/rest"))
if n != 1:
    raise SystemExit("baris connect_uri tidak ditemukan di mods-available/rest")
write(f"{fr}/mods-available/rest", rest)

# Seperti pemasang Node: user@realm diizinkan.
site = f"{fr}/sites-enabled/default"
write(site, re.sub(r"(?m)^(\s*)filter_username", r"\1#filter_username", read(site)))
clients = f"{fr}/clients.conf"
text = read(clients)
if "$INCLUDE clients.d/" not in text:
    write(clients, text + "\n$INCLUDE clients.d/\n")
PY
ln -sf ../mods-available/sql "$FR/mods-enabled/sql"
ln -sf ../mods-available/rest "$FR/mods-enabled/rest"
[ -f "$FR/sites-available/coa" ] && ln -sf ../sites-available/coa "$FR/sites-enabled/coa"
write_nas

# MS-CHAPv2 (PPPoE MikroTik) butuh MD4, yang dimatikan bawaan OpenSSL 3.
CNF=/etc/ssl/openssl.cnf
if [ -f "$CNF" ] && ! grep -q legacy_sect "$CNF"; then
  cp "$CNF" "$CNF.bak.$(date +%Y%m%d%H%M%S)"
  CNF="$CNF" python3 -I - <<'PY'
import os, re
path = os.environ["CNF"]
text = open(path).read()
providers = "[provider_sect]\ndefault = default_sect\nlegacy = legacy_sect\n"
if re.search(r"(?m)^\[provider_sect\]", text):
    text = re.sub(r"(?m)^\[provider_sect\][ \t]*$", "[provider_sect]\nlegacy = legacy_sect", text, count=1)
elif re.search(r"(?m)^openssl_conf\s*=", text):
    raise SystemExit("openssl.cnf tidak dikenali; aktifkan provider legacy secara manual")
else:
    text = "openssl_conf = openssl_init\n\n" + text + "\n[openssl_init]\nproviders = provider_sect\n\n" + providers
if "[default_sect]\nactivate" not in text:
    text = re.sub(r"(?m)^\[default_sect\].*$", "[default_sect]\nactivate = 1", text) if "[default_sect]" in text else text + "\n[default_sect]\nactivate = 1\n"
text += "\n[legacy_sect]\nactivate = 1\n"
open(path, "w").write(text)
PY
  echo "OpenSSL: provider legacy diaktifkan"
fi

chown -R freerad:freerad "$FR"

say "4. Uji konfigurasi dan jalankan"
freeradius -XC >/tmp/freeradius-uji.log 2>&1 || { tail -20 /tmp/freeradius-uji.log | sed -E 's/((password|secret)\s*=\s*).*/\1***/'; fail "konfigurasi ditolak"; }
restart || fail "FreeRADIUS tidak hidup; periksa: journalctl -u freeradius -n 40"
DONE=1
echo "freeradius: active"

say "5. Uji jalur RADIUS -> backend Rust"
# Nama acak yang tidak terdaftar: backend harus menolaknya dengan pesan miliknya. Tidak ada akun yang dibuat.
USERNAME="uji-$(openssl rand -hex 4)"
cleanup() { query "DELETE FROM radpostauth WHERE username='$USERNAME'" || true; }
trap cleanup EXIT
LOCAL=$(awk '/^client localhost \{/{f=1} f && $1=="secret"{print $3; exit}' "$FR/clients.conf" | tr -d '"')
ANSWER=$(radtest "$USERNAME" "$(openssl rand -hex 8)" 127.0.0.1 0 "$LOCAL" 2>&1 || true)
case "$ANSWER" in
  *"Tidak Terdaftar"*) echo "FreeRADIUS menjawab dan backend Rust dipanggil (pengguna tak dikenal ditolak)";;
  *Access-Reject*) fail "FreeRADIUS menjawab, tetapi backend Rust tidak dipanggil; periksa: pm2 logs salfanet-rust";;
  *) fail "FreeRADIUS tidak menjawab; periksa: systemctl stop freeradius && freeradius -X";;
esac

# Salinan tetap, karena checkout $RUST_DIR bisa berpindah commit saat pembaruan.
install -m 755 "$0" "$HELPER"
cat > "$CRON" <<EOT
PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
* * * * * root RUST_DIR=$RUST_DIR WEB_DIR=$WEB_DIR flock -n /run/salfanet-freeradius.lock $HELPER nas >/dev/null 2>&1
EOT
chmod 644 "$CRON"
fingerprint > "$MARK"

echo
echo "Selesai. Buka port 1812/udp, 1813/udp, 3799/udp dari MikroTik ke server ini."
echo "Router yang ditambah atau diubah di panel masuk otomatis dalam 1 menit."
