#!/bin/sh
# Stands in for FreeRADIUS radclient in writes-profiles-routers.mjs: keeps the arguments and attributes, then accepts
# every disconnect and refuses a CoA, except for customers whose name ends in _ack.
body=$(cat)
{ echo "$*"; echo "$body"; echo '--end--'; } >> "$RADCLIENT_LOG"
case "$9:$body" in
  coa:*_ack*) echo 'Received CoA-ACK Id 1' ;;
  coa:*) echo 'Received CoA-NAK Id 1' ;;
  *) echo 'Received Disconnect-ACK Id 1' ;;
esac
