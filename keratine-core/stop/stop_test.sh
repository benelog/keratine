#!/bin/bash
# Sends signals to a server in a child process, as a container's runtime does, and checks how it stops: at once when
# idle, after a request in hand has its whole response, within stop_timeout when a handler runs past it, and at once
# on a second signal. Requests go over bash's /dev/tcp, so the test needs no client but bash.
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

# start STOP_TIMEOUT_MILLIS: starts the server, and sets pid and port.
start() {
    : > "$tmp/port"
    "$serve" "$1" > "$tmp/port" 2> "$tmp/err" &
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
