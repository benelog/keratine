#!/usr/bin/env bash
# Measures the server's resident memory over many uploads, or downloads, one after the other.
#
#   tools/far/memory.sh STREAM_BINARY [WORKERS] [UPLOADS] [MIB] [ROUND_TRIP_MS]     # e.g. bazel-bin/example-stream/stream 1 100 64 100
#
# It needs docker, and makes the two containers of tools/far/run.sh. After each upload it reads the server's VmRSS and
# VmHWM; it prints both after the 1st, 2nd, 5th, 10th and 20th upload and after every 20th from there, and again when
# the server has had nothing to do for $IDLE seconds, 5 by default. WORKERS is `default` or a number. $TARGET is the
# route, /sha256 by default, $PROTOCOL curl's option for the protocol, http2-prior-knowledge by default, and $AT_ONCE
# the uploads at once in each turn. With a $TARGET that starts with /export each turn is a GET of it, and MIB counts
# for nothing.
set -euo pipefail

binary=$(realpath "$1")
workers=${2:-default}
uploads=${3:-100}
mib=${4:-64}
round_trip=${5:-100}
at_once=${AT_ONCE:-1}
target=${TARGET:-/sha256}
protocol=${PROTOCOL:-http2-prior-knowledge}
name=keratine-memory-$$

clean() {
    docker rm -f "$name-server" "$name-client" >/dev/null 2>&1 || true
    docker network rm "$name" >/dev/null 2>&1 || true
    docker image rm "$name" >/dev/null 2>&1 || true
}
trap clean EXIT

docker build -q -t "$name" - >/dev/null <<'IMAGE'
FROM ubuntu:24.04
RUN apt-get update -q && apt-get install -qy --no-install-recommends curl iproute2
IMAGE
docker network create "$name" >/dev/null
count=()
[ "$workers" = default ] || count=("$workers")
docker run -d --name "$name-server" --network "$name" --cap-add NET_ADMIN --init -v "$binary:/stream:ro" --entrypoint /stream "$name" 0.0.0.0:8080 "${count[@]}" >/dev/null
docker run -d --name "$name-client" --network "$name" --cap-add NET_ADMIN --init "$name" sleep infinity >/dev/null
for side in server client; do
    docker exec "$name-$side" tc qdisc add dev eth0 root netem delay "$((round_trip * 1000 / 2))us" limit 1000000
done
docker exec "$name-client" sh -c "head -c $((mib * 1048576)) /dev/urandom > /file"
hash=$(docker exec "$name-client" sha256sum /file | cut -d' ' -f1)
# The server is the only child of the container's init.
init=$(docker inspect -f '{{.State.Pid}}' "$name-server")
server=$(pgrep -P "$init")

memory() {
    awk '/^VmRSS/ { rss = $2 } /^VmHWM/ { peak = $2 } END { printf "%6.1f MB now %6.1f MB at most\n", rss / 1000, peak / 1000 }' "/proc/$server/status"
}

echo "$workers workers, round trip ${round_trip} ms, ${at_once} x ${mib} MiB to ${target} by --${protocol}"
printf "%-12s %s\n" "at the start" "$(memory)"
for turn in $(seq "$uploads"); do
    docker exec "$name-client" bash -c '
        send=()
        for each in $(seq '"$at_once"'); do
            [[ "'"$target"'" = /export* ]] || send+=(-T /file)
            send+=("http://'"$name-server"':8080'"$target"'")
        done
        curl -sS -Z --'"$protocol"' "${send[@]}" > /answers
        [[ "'"$target"'" = /export* ]] && exit 0
        right=$(grep -c "^'"$hash"'$" /answers || true)
        [ "$right" = '"$at_once"' ] || { echo "$right of '"$at_once"' answers are right:" >&2; cat /answers >&2; exit 1; }'
    case $turn in 1|2|5|10|*[02468]0) printf "%-12s %s\n" "$turn" "$(memory)" ;; esac
done
sleep "${IDLE:-5}"
printf "%-12s %s\n" "idle" "$(memory)"
