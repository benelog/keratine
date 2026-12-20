#!/bin/bash
# Runs example-todo with standard error and its log file on /dev/full, whose every write fails with ENOSPC, as a full
# disk's does (#74): it has to answer requests meanwhile, and exit 0 on SIGTERM, not die of a panic in a message it
# couldn't write, as eprintln! made it with SIGILL and status 132. The server can't say its port on standard error,
# so the test reads it from /proc, and requests go over bash's /dev/tcp.
set -u
todo="$1"
tmp="${TEST_TMPDIR:-$(mktemp -d)}"
pid=""

fail() {
    echo "FAIL: $*" >&2
    if [ -n "$pid" ]; then kill -KILL "$pid" 2>/dev/null; fi
    exit 1
}

# port_of PID: the TCP port that the process listens on, from the inodes of its sockets and /proc/net/tcp's listening
# entries (state 0A), or nothing yet.
port_of() {
    local inodes hex
    inodes=" $(for fd in /proc/"$1"/fd/*; do readlink "$fd"; done 2>/dev/null | sed -n 's/^socket:\[\([0-9]*\)\]$/\1/p' | tr '\n' ' ')"
    hex=$(awk -v inodes="$inodes" '$4 == "0A" && index(inodes, " " $10 " ") { split($2, local, ":"); print local[2]; exit }' /proc/net/tcp)
    if [ -n "$hex" ]; then printf '%d\n' "0x$hex"; fi
}

# get PATH: sends a request and closes the connection, and sets response.
get() {
    exec 3<>"/dev/tcp/127.0.0.1/$port" || fail "cannot connect"
    printf 'GET %s HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n' "$1" >&3
    response=$(cat <&3)
    exec 3<&-
}

"$todo" --port 0 --workers 2 --db "$tmp/todo.db" --log /dev/full 2>/dev/full &
pid=$!
port=""
for _ in $(seq 400); do
    if ! kill -0 "$pid" 2>/dev/null; then wait "$pid"; fail "it exited while starting, with status $?"; fi
    port=$(port_of "$pid")
    if [ -n "$port" ]; then break; fi
    sleep 0.05
done
[ -n "$port" ] || fail "it didn't listen"

# Each request's line fails on the console and in the file, and kera-log's report of it fails too.
for path in /health /api/todos /health; do
    get "$path"
    case "$response" in
        "HTTP/1.1 200 OK"$'\r\n'*) ;;
        *) fail "$path: not answered: $response" ;;
    esac
done
echo "answered /health and /api/todos with every log write failing"

kill -TERM "$pid"
for _ in $(seq 1500); do
    if ! kill -0 "$pid" 2>/dev/null; then break; fi
    sleep 0.01
done
if kill -0 "$pid" 2>/dev/null; then fail "it didn't exit"; fi
wait "$pid"
status=$?
pid=""
[ "$status" -eq 0 ] || fail "exit status $status on SIGTERM"
echo "SIGTERM: exit 0"
