#!/bin/sh
# Stands in for FreeRADIUS radclient in router-access-diff.mjs: keeps the arguments and the attributes, then says
# the router acknowledged.
{ echo "$*"; cat; echo '--end--'; } >> "$RADCLIENT_LOG"
echo 'Received Disconnect-ACK Id 1'
