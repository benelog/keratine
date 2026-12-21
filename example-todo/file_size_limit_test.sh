#!/bin/bash
# Runs example-todo under `ulimit -f` with a log file a few hundred bytes short of the limit, so that its request lines
# reach it (#77). Linux ends a process that writes a file at its size limit with SIGXFSZ, status 153, unless the signal
# is ignored, which Rattle's std can't do; kera-log's RollingFile drops the records that would pass the limit instead.
# The test sees it answer every request, keep the file within the limit, say on standard error that records were
# dropped, and exit 0 on SIGTERM. The port is read from /proc and requests go over bash's /dev/tcp, as in
# full_disk_test.sh.
set -u
todo="$1"
tmp="${TEST_TMPDIR:-$(mktemp -d)}"
pid=""
# In bash's 1024-byte blocks: 64 KiB, which the database and standard error stay well within.
blocks=64
limit=$((blocks * 1024))
log="$tmp/logs/todo.log"

fail() {
    echo "FAIL: $*" >&2
    if [ -n "$pid" ] && ! kill -0 "$pid" 2>/dev/null; then
        wait "$pid"
        echo "it had exited with status $? (153 is SIGXFSZ)" >&2
        pid=""
    fi
    if [ -n "$pid" ]; then kill -KILL "$pid" 2>/dev/null; fi
    echo "--- standard error:" >&2
    cat "$tmp/stderr" >&2 2>/dev/null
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

# A log that an earlier run left 300 bytes short of the limit, in lines as long as a request's.
mkdir -p "$tmp/logs"
line="2026-12-21 00:00:00,000 INFO  [keratine-worker-0] keratine.request - GET /health 200 0 ms, from an earlier run"
: >"$log"
while [ $(($(stat -c %s "$log") + ${#line} + 1)) -le $((limit - 300)) ]; do echo "$line" >>"$log"; done
before=$(stat -c %s "$log")

(ulimit -f "$blocks" && exec "$todo" --port 0 --workers 2 --db "$tmp/todo.db" --log "$log") >"$tmp/stdout" 2>"$tmp/stderr" &
pid=$!
port=""
for _ in $(seq 400); do
    if ! kill -0 "$pid" 2>/dev/null; then wait "$pid"; fail "it exited while starting, with status $?"; fi
    port=$(port_of "$pid")
    if [ -n "$port" ]; then break; fi
    sleep 0.05
done
[ -n "$port" ] || fail "it didn't listen"
grep -q "^Max file size *$limit *$limit *bytes" /proc/"$pid"/limits || fail "the limit isn't $limit bytes: $(grep 'Max file size' /proc/"$pid"/limits)"
echo "pid $pid, port $port, file size limit $limit bytes, log $before bytes"

# Each request's line goes to the file until the next would pass the limit; the writer takes them every 10 ms, so a
# pause between requests makes a batch of each.
for i in $(seq 20); do
    get /health
    case "$response" in
        "HTTP/1.1 200 OK"$'\r\n'*) ;;
        *) fail "request $i: not answered: $response" ;;
    esac
    sleep 0.03
done
get /api/todos
case "$response" in
    "HTTP/1.1 200 OK"$'\r\n'*) ;;
    *) fail "/api/todos: not answered: $response" ;;
esac
kill -0 "$pid" 2>/dev/null || fail "it died"
echo "answered 21 requests with the log at its limit"

after=$(stat -c %s "$log")
[ "$after" -gt "$before" ] || fail "nothing was logged: $after bytes"
[ "$after" -le "$limit" ] || fail "the log passed the limit: $after bytes"
grep -q "file size limit of $limit bytes" "$tmp/stderr" || fail "standard error doesn't say that records were dropped"
echo "log $after bytes, within the limit; standard error: $(grep "file size limit" "$tmp/stderr" | head -1)"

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
