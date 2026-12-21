#!/bin/bash
# Starts the server under a soft limit on descriptors of 1,024 below the hard one, as systemd gives a service, and
# checks that it says at startup that the soft limit holds max_connections' default at 768 and how to raise it (#79);
# under a soft limit equal to the hard one it says nothing. Rattle's std can't raise the soft limit itself.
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

hard=$(ulimit -Hn)
if [ "$hard" = unlimited ] || [ "$hard" -le 1024 ]; then
    echo "SKIP: the hard limit on descriptors is $hard, not above 1024"
    exit 0
fi

# run SOFT: starts the server under that soft limit, stops it with SIGTERM once it serves, and leaves its log in err.
run() {
    : > "$tmp/port"
    ( ulimit -Sn "$1" && exec "$serve" 5000 ) > "$tmp/port" 2> "$tmp/err" &
    pid=$!
    port=""
    for _ in $(seq 200); do
        port=$(head -n 1 "$tmp/port")
        if [ -n "$port" ]; then break; fi
        sleep 0.05
    done
    [ -n "$port" ] || fail "the server didn't start under a soft limit of $1"
    kill -TERM "$pid"
    wait "$pid"
    status=$?
    pid=""
    [ "$status" -eq 0 ] || fail "exit status $status under a soft limit of $1"
}

kept=$(( hard / 4 < 1024 ? hard / 4 : 1024 ))
allowed=$(( hard - kept ))

run 1024
expected="keratine: the soft limit of 1024 descriptors holds max_connections' default at 768, where the hard limit of $hard would allow $allowed; \`ulimit -n $hard\` before the server starts"
grep -qF "$expected" "$tmp/err" || fail "no note under a soft limit of 1024; expected: $expected"
grep -F "soft limit" "$tmp/err"

run "$hard"
if grep -qF "soft limit" "$tmp/err"; then fail "a note where the soft limit is the hard one"; fi

echo "PASS"
