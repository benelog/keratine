# What the shell tests of example-todo share: each sources this, starts the program in the background with its standard
# error in $tmp/stderr if it can, and sets pid. The port is read from /proc, since a test may take away the output that
# would say it, and requests go over bash's /dev/tcp, so a test needs no client.
tmp="${TEST_TMPDIR:-$(mktemp -d)}"
pid=""

# fail MESSAGE: ends the test, and the program with it, showing how it ended if it had, and its standard error.
fail() {
    echo "FAIL: $*" >&2
    if [ -n "$pid" ]; then
        if kill -0 "$pid" 2>/dev/null; then
            kill -KILL "$pid" 2>/dev/null
        else
            wait "$pid"
            echo "it had exited with status $?" >&2
        fi
    fi
    if [ -s "$tmp/stderr" ]; then
        echo "--- standard error:" >&2
        cat "$tmp/stderr" >&2
    fi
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

# listening: waits up to 20 s until the program listens, and sets port.
listening() {
    port=""
    for _ in $(seq 400); do
        kill -0 "$pid" 2>/dev/null || fail "it exited while starting"
        port=$(port_of "$pid")
        if [ -n "$port" ]; then return; fi
        sleep 0.05
    done
    fail "it didn't listen"
}

# get PATH: sends a request and closes the connection, and sets response.
get() {
    exec 3<>"/dev/tcp/127.0.0.1/$port" || fail "cannot connect"
    printf 'GET %s HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n' "$1" >&3
    response=$(cat <&3)
    exec 3<&-
}

# stop: sends SIGTERM and waits up to 15 s for the program to exit, which has to be with 0.
stop() {
    local status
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
}
