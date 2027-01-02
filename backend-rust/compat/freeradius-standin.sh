#!/usr/bin/env bash
# Stands in for systemctl, pgrep, ps, radtest and freeradius (by the name it is installed under). The service state is one file
# per backend, FR_STATE; nothing on the machine is started or stopped.
: "${FR_STATE:?}"
active() { [ "$(cat "$FR_STATE" 2>/dev/null)" = active ]; }
case "$(basename "$0")" in
  systemctl)
    case "$1" in
      is-active) if active; then echo active; else echo inactive; exit 3; fi;;
      start|restart) echo "$1" >> "$FR_STATE.log"; echo active > "$FR_STATE";;
      stop) echo stop >> "$FR_STATE.log"; echo inactive > "$FR_STATE";;
      status) if active; then printf '     Active: active (running) since Thu 2026-10-01 02:00:34 WIB; %s ago\n' "$(cat "$FR_STATE.ago" 2>/dev/null || echo 43s)"; else echo '     Active: inactive (dead)'; exit 3; fi;;
      show) case "$*" in *--timestamp=unix*) echo "@1790000000";; *) date -d @1790000000 '+%a %Y-%m-%d %H:%M:%S %Z';; esac;;
    esac;;
  pgrep) active && echo 4242;;
  ps) case "$*" in *%cpu*) echo " 1.5  2.0";; *rss*) echo "20480";; esac;;
  freeradius)
    if [[ "${1:-}" == -C* ]]; then
      fr=${SALFANET_FR_DIR:-/etc/freeradius/3.0}
      if grep -qs BROKEN "$fr/users" "$fr/clients.conf"; then echo "users: parse error" >&2; exit 1; fi
    else echo "radiusd: FreeRADIUS Version 3.0.26, for host x86_64"; fi;;
  radtest)
    echo "$*" >> "$FR_STATE.radtest"
    echo "Sent Access-Request Id 1"
    if [ "$1" = benar ]; then printf 'Received Access-Accept Id 1 from 127.0.0.1:1812\n\tFramed-IP-Address = 10.0.0.1\n\tReply-Message = "halo"\n'
    else echo 'Received Access-Reject Id 1'; echo 'radtest: rejected' >&2; exit 1; fi;;
esac
