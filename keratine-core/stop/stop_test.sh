#!/bin/bash
# Sends signals to a server in a child process, as a container's runtime does, and checks how it stops: at once when
# idle, after a request in hand has its whole response, within stop_timeout when a handler runs past it, and at once
# on a second signal. With a drain (#62), it checks that the server goes on accepting for the drain, says
# Connection: close and HTTP/2's GOAWAY meanwhile, refuses connections after it, and that a second signal ends the
# drain. Requests go over bash's /dev/tcp, so the test needs no client but bash, and od reads HTTP/2's frames.
set -u
serve="$1"
tmp="${TEST_TMPDIR:-$(mktemp -d)}"
pid=""

fail() {
    echo "FAIL: $*" >&2
    if [ -n "$pid" ]; then kill -KILL "$pid" 2>/dev/null; fi
    cat "$tmp/err" >&2 2>/dev/null
    exit 1
}

now_millis() { echo $(( $(date +%s%N) / 1000000 )); }

# start STOP_TIMEOUT_MILLIS [DRAIN_MILLIS]: starts the server, and sets pid and port.
start() {
    : > "$tmp/port"
    "$serve" "$@" > "$tmp/port" 2> "$tmp/err" &
    pid=$!
    port=""
    for _ in $(seq 200); do
        port=$(head -n 1 "$tmp/port")
        if [ -n "$port" ]; then return; fi
        sleep 0.05
    done
    fail "the server didn't start"
}

# ask MILLIS: sends a request for /slow/MILLIS on descriptor 3, on a connection that asks to be kept alive.
ask() {
    exec 3<>"/dev/tcp/127.0.0.1/$port" || fail "cannot connect"
    printf 'GET /slow/%s HTTP/1.1\r\nHost: x\r\n\r\n' "$1" >&3
}

# ended SINCE: waits up to 15 s for the server to exit, and sets status and took, in milliseconds since SINCE.
ended() {
    for _ in $(seq 1500); do
        if ! kill -0 "$pid" 2>/dev/null; then break; fi
        sleep 0.01
    done
    if kill -0 "$pid" 2>/dev/null; then fail "the server didn't exit"; fi
    wait "$pid"
    status=$?
    took=$(( $(now_millis) - $1 ))
    pid=""
}

# Idle: it exits 0 at once, on SIGTERM and on SIGINT.
for signal in TERM INT; do
    start 5000
    began=$(now_millis)
    kill -"$signal" "$pid"
    ended "$began"
    [ "$status" -eq 0 ] || fail "idle, SIG$signal: exit status $status"
    [ "$took" -lt 1000 ] || fail "idle, SIG$signal: took $took ms"
    echo "idle, SIG$signal: exit 0 in $took ms"
done

# A request in hand: it gets its whole response, a new connection is refused meanwhile, and the server exits 0.
start 5000
ask 1000
sleep 0.3
began=$(now_millis)
kill -TERM "$pid"
sleep 0.2
if (exec 4<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then fail "a new connection was taken while stopping"; fi
response=$(cat <&3)
exec 3<&-
ended "$began"
[ "$status" -eq 0 ] || fail "in hand: exit status $status"
case "$response" in
    "HTTP/1.1 200 OK"$'\r\n'*"Connection: close"$'\r\n'*$'\r\n'slow) ;;
    *) fail "in hand: the response was cut: $response" ;;
esac
[ "$took" -ge 500 ] && [ "$took" -lt 2000 ] || fail "in hand: took $took ms"
echo "in hand: the whole response, a refused connection, and exit 0 in $took ms"

# A handler that runs past stop_timeout: the server exits 0 within it, and the response is cut.
start 500
ask 10000
sleep 0.3
began=$(now_millis)
kill -TERM "$pid"
response=$(cat <&3)
exec 3<&-
ended "$began"
[ "$status" -eq 0 ] || fail "past the deadline: exit status $status"
[ -z "$response" ] || fail "past the deadline: a response came: $response"
[ "$took" -ge 500 ] && [ "$took" -lt 1500 ] || fail "past the deadline: took $took ms"
echo "past the deadline: cut, and exit 0 in $took ms"

# A second signal while stopping ends it at once, with 143, as SIGTERM's default action would have.
start 5000
ask 10000
sleep 0.3
began=$(now_millis)
kill -TERM "$pid"
sleep 0.2
kill -TERM "$pid"
ended "$began"
exec 3<&-
[ "$status" -eq 143 ] || fail "a second signal: exit status $status"
[ "$took" -lt 1000 ] || fail "a second signal: took $took ms"
echo "a second signal: exit 143 in $took ms"

# ---- A drain (#62): every run above had none, which is the default.

# During the drain, a request in hand and a new connection are served with Connection: close; after it, a new
# connection is refused, and the server stops as without one.
start 5000 1500
ask 300
sleep 0.1
began=$(now_millis)
kill -TERM "$pid"
sleep 0.3
exec 4<>"/dev/tcp/127.0.0.1/$port" || fail "draining: a new connection was refused"
printf 'GET /slow/0 HTTP/1.1\r\nHost: x\r\n\r\n' >&4
fresh=$(cat <&4)
exec 4<&-
in_hand=$(cat <&3)
exec 3<&-
answered=$(( $(now_millis) - began ))
[ "$answered" -lt 1500 ] || fail "draining: the answers took $answered ms"
for response in "$fresh" "$in_hand"; do
    case "$response" in
        "HTTP/1.1 200 OK"$'\r\n'*"Connection: close"$'\r\n'*$'\r\n'slow) ;;
        *) fail "draining: not an answer with Connection: close: $response" ;;
    esac
done
sleep 1.4
if (exec 4<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then fail "a new connection was taken after the drain"; fi
ended "$began"
[ "$status" -eq 0 ] || fail "draining: exit status $status"
[ "$took" -ge 1500 ] && [ "$took" -lt 2500 ] || fail "draining: took $took ms"
grep -q "keratine: SIGTERM came; draining for 1500 ms, then stopping within 5000 ms" "$tmp/err" || fail "draining: the log didn't say so"
echo "draining: a new connection answered with Connection: close at $answered ms, refused after, and exit 0 in $took ms"

# An HTTP/2 connection with prior knowledge and a stream open at the signal: the first GOAWAY, for stream 2^31 - 1,
# comes before the stream's answer, and the second, for stream 1, when the drain ends. The request's HEADERS are
# HPACK's static entries for GET and http, and :path and :authority as literals with indexed names (RFC 7541, C.2.2).
start 5000 1500
exec 3<>"/dev/tcp/127.0.0.1/$port" || fail "cannot connect"
printf 'PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n\x00\x00\x00\x04\x00\x00\x00\x00\x00' >&3
printf '\x00\x00\x10\x01\x05\x00\x00\x00\x01\x82\x86\x04\x09/slow/600\x01\x01x' >&3
sleep 0.2
began=$(now_millis)
kill -TERM "$pid"
frames=$(od -An -v -tx1 <&3 | tr -d ' \n')
exec 3<&-
closed=$(( $(now_millis) - began ))
ended "$began"
[ "$status" -eq 0 ] || fail "http/2: exit status $status"
# GOAWAY: a length of 8, type 7, no flags, stream 0, then the last stream and NO_ERROR. DATA: "slow" ending stream 1.
goaway="000008""07""00""00000000"
soon="$goaway""7fffffff""00000000"
last="$goaway""00000001""00000000"
data="000004""00""01""00000001""736c6f77"
case "$frames" in
    *"$soon"*"01040000000188"*"$data"*"$last"*) ;;
    *) fail "http/2: not GOAWAY, the answer, then the last GOAWAY: $frames" ;;
esac
[ "$closed" -ge 1400 ] && [ "$closed" -lt 2500 ] || fail "http/2: closed after $closed ms"
echo "http/2: GOAWAY for 2^31 - 1, the whole answer, GOAWAY for stream 1 and the close at $closed ms, and exit 0"

# A second signal during the drain ends it and stops at once, and a third while it stops ends the process, as #56's
# second does.
start 5000 10000
began=$(now_millis)
kill -INT "$pid"
sleep 0.3
kill -INT "$pid"
ended "$began"
[ "$status" -eq 0 ] || fail "a second signal while draining: exit status $status"
[ "$took" -lt 1500 ] || fail "a second signal while draining: took $took ms"
grep -q "keratine: SIGINT came again while draining; stopping within 5000 ms" "$tmp/err" || fail "a second signal while draining: the log didn't say so"
echo "a second signal while draining: exit 0 in $took ms"

start 5000 10000
ask 10000
sleep 0.3
began=$(now_millis)
kill -TERM "$pid"
sleep 0.3
kill -TERM "$pid"
sleep 0.3
kill -TERM "$pid"
ended "$began"
exec 3<&-
[ "$status" -eq 143 ] || fail "a third signal: exit status $status"
[ "$took" -lt 1500 ] || fail "a third signal: took $took ms"
echo "a third signal: exit 143 in $took ms"
