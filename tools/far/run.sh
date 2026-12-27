#!/usr/bin/env bash
# Measures how fast an upload goes to a server that is far away, over HTTP/1.1 and HTTP/2.
#
#   tools/far/run.sh STREAM_BINARY [ROUND_TRIP_MS] [MIB] [RUNS]     # e.g. bazel-bin/example-stream/stream 100 32 3
#
# It needs docker. The server and the client are two containers on a network of their own, and `tc netem` holds back
# what each sends by half of the round trip, inside its own network namespace, so nothing of the host's network changes.
# curl sends MIB of random bytes with PUT to $TARGET, by default /sha256, whose handler takes the body as it comes;
# /whole-sha256 takes one of up to 10 MiB whole. Each answer is compared with `sha256sum`. $AT_ONCE uploads go at
# once, 1 by default, over HTTP/2 as streams of one connection and over HTTP/1.1 on a connection each; the rate is that of
# all of them together, with the connection's opening. $RATE limits the line each way, as `100mbit`; without it only the
# windows do. $RMEM sets the server's tcp_rmem, as `4096 16777216 33554432`, and WATCH=1 prints for how much of each upload
# the client waited for the server's TCP window, and how large that grew, by `ss` every 50 ms. The containers, the
# network and the image with curl and tc are removed at the end.
set -euo pipefail

binary=$(realpath "$1")
round_trip=${2:-100}
mib=${3:-32}
runs=${4:-3}
at_once=${AT_ONCE:-1}
target=${TARGET:-/sha256}
name=keratine-far-$$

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
docker run -d ${RMEM:+--sysctl "net.ipv4.tcp_rmem=$RMEM"} --name "$name-server" --network "$name" --cap-add NET_ADMIN --init -v "$binary:/stream:ro" --entrypoint /stream "$name" 0.0.0.0:8080 >/dev/null
docker run -d --name "$name-client" --network "$name" --cap-add NET_ADMIN --init "$name" sleep infinity >/dev/null
for side in server client; do
    # netem holds 1,000 packets by default, which a fast upload fills.
    docker exec "$name-$side" tc qdisc add dev eth0 root netem delay "$((round_trip * 1000 / 2))us" limit 1000000 ${RATE:+rate "$RATE"}
done
docker exec "$name-client" sh -c "head -c $((mib * 1048576)) /dev/urandom > /file"
hash=$(docker exec "$name-client" sha256sum /file | cut -d' ' -f1)
echo "round trip ${round_trip} ms, ${at_once} x ${mib} MiB to ${target}, tcp_rmem $(docker exec "$name-server" cat /proc/sys/net/ipv4/tcp_rmem | tr '\t' ' ')"

for run in $(seq "$runs"); do
    for protocol in http1.1 http2-prior-knowledge; do
        docker exec "$name-client" bash -c '
            put=()
            for each in $(seq '"$at_once"'); do put+=(-T /file "http://'"$name-server"':8080'"$target"'"); done
            if [ -n "'"${WATCH:-}"'" ]; then
                while :; do ss -tinH state established; sleep 0.05; done > /windows &
                watching=$!
            fi
            began=$(date +%s%N)
            curl -sS -Z --'"$protocol"' "${put[@]}" > /answers
            took=$((($(date +%s%N) - began) / 1000000))
            if [ -n "${watching:-}" ]; then
                kill "$watching"
                limited=$(grep -o "rwnd_limited:[0-9]*ms([0-9.]*%)" /windows | tail -n 1)
                window=$(grep -o "snd_wnd:[0-9]*" /windows | cut -d: -f2 | sort -n | tail -n 1)
                seen="  ${limited:-rwnd_limited:0ms}, the server'"'"'s window up to $((${window:-0} / 1024)) KiB"
            fi
            right=$(grep -c "^'"$hash"'$" /answers || true)
            [ "$right" = '"$at_once"' ] || { echo "$right of '"$at_once"' answers are right:" >&2; cat /answers >&2; exit 1; }
            printf "%-22s %6d ms %8d KB/s%s\n" '"$protocol"' "$took" "$(('"$at_once * $mib"' * 1048576 / took))" "${seen:-}"'
    done
    peak=$(docker exec "$name-server" sh -c "cat /proc/[0-9]*/status" | sed -n "/^Name:.stream$/,/^VmHWM/s/^VmHWM:[^0-9]*//p")
    echo "  the server's peak memory: $peak"
done
