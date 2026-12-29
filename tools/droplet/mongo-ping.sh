#!/usr/bin/env bash
# One real read of the MongoDB (Atlas) behind the droplet's beta, once a day, so that the
# cluster is not taken for an abandoned one. No secrets: a token for a made-up access code,
# then the list of that code's tours - a find() in the database that answers with nothing.
#
# The answer alone proves little: when MongoDB cannot be read, the server logs the error and
# still answers 200 with an empty list. So its journal is read as well.
#
# On the droplet: /root/mongo-ping.sh, root's crontab (17 5 * * *), one line a run in
# /var/log/mongo-ping.log. Exit: 0 read, 1 not.
#   mongo-ping.sh [port] [systemd unit]     (default: 8084 tourcalc-beta)
set -uo pipefail
port=${1:-8084}
unit=${2:-tourcalc-beta}
log=${MONGO_PING_LOG:-/var/log/mongo-ping.log}
base=http://127.0.0.1:$port

say() { echo "$(date '+%F %T') $unit: $*" | tee -a "$log"; }

# A server that keeps its tours elsewhere would pass everything below and touch no MongoDB.
kind=$(curl -sf -m 20 "$base/api/Info/storage") || { say "FAILED: no answer from the server"; exit 1; }
grep -q '"kind":"MongoDb"' <<<"$kind" || { say "FAILED: the server does not store in MongoDB"; exit 1; }

since=$(date '+%F %T')
token=$(curl -sf -m 20 "$base/api/Auth/token/code/mongo-ping-$RANDOM$RANDOM") || { say "FAILED: no answer from the server"; exit 1; }
# Longer than the driver's own 30 s wait for a server.
curl -sf -m 60 -o /dev/null -H "Authorization: bearer $token" "$base/api/Tour/all/suggested" || { say "FAILED: the list was not answered"; exit 1; }
sleep 1
journal=$(journalctl -u "$unit" --since "$since" --no-pager 2>&1) || { say "FAILED: cannot read the journal"; exit 1; }
if grep -q "MongoDB read failed" <<<"$journal"; then say "FAILED: MongoDB read failed (see journalctl -u $unit)"; exit 1; fi
say "ok"
