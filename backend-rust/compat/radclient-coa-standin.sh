#!/bin/sh
# Stands in for FreeRADIUS radclient in writes-radius-coa.mjs: keeps the arguments and attributes, then answers by the
# address asked: 192.0.2.222 refuses, .223 refuses a CoA but accepts a disconnect, .224 is silent, the rest accept.
{ echo "$*"; cat; echo '--end--'; } >> "$RADCLIENT_LOG"
case "$8:$9" in
  192.0.2.222:*:coa) echo 'Received CoA-NAK Id 1' ;;
  192.0.2.222:*:disconnect) echo 'Received Disconnect-NAK Id 1' ;;
  192.0.2.223:*:coa) echo 'Received CoA-NAK Id 1' ;;
  192.0.2.224:*) echo '(0) No reply from server' ;;
  *:coa) echo 'Received CoA-ACK Id 1' ;;
  *) echo 'Received Disconnect-ACK Id 1' ;;
esac
