#!/usr/bin/env bash
# Shows how long a server takes to end a stream whose client vanished without a word, as one whose machine lost power.
#
#   tools/vanish/run.sh STREAM_BINARY [PATH]         # e.g. bazel-bin/example-stream/stream /events
#
# /events sends something each second; /quiet says a line and then nothing, so only the server's probes tell (#195).
# It needs docker. The server and the client are two containers on a network of their own, so nothing of the host's
# network changes; the client reads the stream for a few seconds and is then disconnected from the network, so that the
# server gets no FIN, no reset and no acknowledgement from it. What is timed ends as the server closes its socket.
# The containers and the network are removed at the end. $IMAGE is any image with bash and coreutils; $LIMIT, in seconds,
# is how long to wait, 1,200 by default, which is past what Linux takes with its defaults.
set -euo pipefail

binary=$(realpath "$1")
path=${2:-/events}
image=${IMAGE:-ubuntu:24.04}
limit=${LIMIT:-1200}
name=keratine-vanish-$$

clean() {
    docker rm -f "$name-server" "$name-client" >/dev/null 2>&1 || true
    docker network rm "$name" >/dev/null 2>&1 || true
}
trap clean EXIT

docker network create "$name" >/dev/null
docker run -d --name "$name-server" --network "$name" --init -v "$binary:/stream:ro" --entrypoint /stream "$image" 0.0.0.0:8080 >/dev/null

# The connections that the server holds: its sockets that /proc/net/tcp has with a peer.
held() {
    docker exec "$name-server" bash -c '
        pid=$(for each in /proc/[0-9]*; do [ "$(cat $each/comm 2>/dev/null)" = stream ] && echo ${each#/proc/}; done)
        open=0
        for socket in $(ls -l /proc/$pid/fd | grep -o "socket:\[[0-9]*\]" | tr -dc "0-9\n"); do
            grep -Eq "^ *[0-9]+: [0-9A-F]+:[0-9A-F]+ [0-9A-F]+:0000 0A .* $socket " /proc/net/tcp || open=$((open + 1))
        done
        echo $open'
}

address=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$name-server")
sleep 1
before=$(held)
docker run -d --name "$name-client" --network "$name" --init --entrypoint bash "$image" -c "
    exec 3<>/dev/tcp/$address/8080
    printf 'GET $path HTTP/1.1\r\nHost: x\r\n\r\n' >&3
    cat <&3" >/dev/null
sleep 5
during=$(held)
[ "$during" -gt "$before" ] || { echo "the server has no connection from the client" >&2; docker logs "$name-server" >&2; exit 1; }
echo "tcp_retries2 $(docker exec "$name-server" cat /proc/sys/net/ipv4/tcp_retries2), the client got $(docker logs "$name-client" 2>&1 | wc -c) bytes of $path"

docker network disconnect "$name" "$name-client"
began=$(date +%s%N)
while [ "$(held)" -gt "$before" ]; do
    took=$((($(date +%s%N) - began) / 1000000))
    [ "$took" -lt "$((limit * 1000))" ] || { echo "still open after $limit s"; exit 1; }
    sleep 0.2
done
took=$((($(date +%s%N) - began) / 1000000))
printf 'the server closed the connection %d.%d s after its client vanished\n' $((took / 1000)) $((took % 1000 / 100))
