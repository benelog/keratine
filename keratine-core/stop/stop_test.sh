#!/bin/bash
# Sends signals to a server in a child process, as a container's runtime does, and checks how it stops: at once when
# idle, after a request in hand has its whole response, within stop_timeout when a handler runs past it, and at once
# on a second signal. With a drain (#62), it checks that the server goes on accepting for the drain, says
# Connection: close and HTTP/2's GOAWAY meanwhile, refuses connections after it, and that a second signal ends the
# drain. Requests go over bash's /dev/tcp, so the test needs no client but bash, and od reads HTTP/2's frames.
#
# No step counts on what the server has done by a certain time, which a loaded machine makes false (#224). Each waits
# for what it needs: the handler of /held says in a file that it has a request and keeps it until the test makes
# another, /state says that the drain has begun, and a refused connection that the stop has. A step that has to come "at
# once" runs with a timeout or a drain of LONG, which it would wait out if it were wrong, and gets LIMIT, which is a
# third of that. The lower limits, on a drain and on stop_timeout, hold however slow the machine is.
set -u
serve="$1"
tmp="${TEST_TMPDIR:-$(mktemp -d)}"
pid=""
LONG=60000
LIMIT=20

fail() {
    echo "FAIL: $*" >&2
    if [ -n "$pid" ]; then kill -KILL "$pid" 2>/dev/null; fi
    cat "$tmp/err" >&2 2>/dev/null
    exit 1
}

now_millis() { echo $(( $(date +%s%N) / 1000000 )); }

# await WHAT COMMAND...: runs the command until it succeeds, for up to LIMIT seconds; WHAT is what the test then lacks.
await() {
    local what="$1" until=$(( SECONDS + LIMIT ))
    shift
    while ! "$@"; do
        if [ "$SECONDS" -gt "$until" ]; then fail "$what, in $LIMIT s"; fi
        sleep 0.02
    done
}

# start STOP_TIMEOUT_MILLIS [DRAIN_MILLIS]: starts the server, and sets pid and port.
start() {
    rm -f "$tmp/held" "$tmp/go"
    : > "$tmp/port"
    "$serve" "$1" "${2:-0}" "$tmp" > "$tmp/port" 2> "$tmp/err" &
    pid=$!
    await "the server didn't start" said_port
}
said_port() { IFS= read -r port < "$tmp/port"; }

# signal NAME: sends the signal, and sets began to the time just before it.
signal() {
    began=$(now_millis)
    kill -"$1" "$pid" || fail "the server had exited before SIG$1"
}

# connect: opens a connection on descriptor 4, and fails if it is refused. refused: whether one is.
connect() { { exec 4<>"/dev/tcp/127.0.0.1/$port"; } 2>/dev/null; }
refused() { ! (connect); }

# hold: sends a request for /held on descriptor 3, on a connection that asks to be kept alive, and waits until its
# handler has it. go: lets the handler answer.
hold() {
    exec 3<>"/dev/tcp/127.0.0.1/$port" || fail "cannot connect"
    printf 'GET /held HTTP/1.1\r\nHost: x\r\n\r\n' >&3
    held
}
held() { await "no handler had the request" test -e "$tmp/held"; }
go() { : > "$tmp/go"; }

# receive FD: sets response to all that comes on the descriptor until the server closes the connection.
receive() {
    response=$(timeout "$LIMIT" cat <&"$1" 2>/dev/null)
    if [ $? -eq 124 ]; then fail "the server didn't close a connection in $LIMIT s; it had sent: $response"; fi
}

# state [FIELD]: sets response to that of a request for /state on a new connection, with the header field if one is given.
state() {
    connect || fail "a new connection was refused while the server drains"
    printf 'GET /state HTTP/1.1\r\nHost: x\r\n%b\r\n' "${1:+$1\r\n}" >&4
    receive 4
    exec 4<&-
}
says_draining() {
    state "Connection: close"
    case "$response" in *$'\r\n\r\n'draining) return 0 ;; *) return 1 ;; esac
}
drains() { await "the server didn't begin to drain" says_draining; }
stops() { await "a new connection was still taken after $1" refused; }

# whole BODY WHERE: checks that response is a whole answer with the body, which says Connection: close.
whole() {
    case "$response" in
        "HTTP/1.1 200 OK"$'\r\n'*$'\r\n\r\n'"$1") ;;
        *) fail "$2: not a whole answer: $response" ;;
    esac
    case "$response" in
        *$'\r\n'"Connection: close"$'\r\n'*) ;;
        *) fail "$2: an answer without Connection: close: $response" ;;
    esac
}

# ended STATUS WHERE: waits for the server to exit, checks its status, and sets took, in milliseconds since began.
ended() {
    await "$2: the server didn't exit" gone
    wait "$pid"
    local status=$?
    took=$(( $(now_millis) - began ))
    pid=""
    [ "$status" -eq "$1" ] || fail "$2: exit status $status, not $1"
}
gone() { ! kill -0 "$pid" 2>/dev/null; }

# logged LINE WHERE: checks that the server's log has the line.
logged() { grep -qF "$1" "$tmp/err" || fail "$2: the log didn't say: $1"; }

# Idle: it exits 0 without waiting for stop_timeout, on SIGTERM and on SIGINT.
for name in TERM INT; do
    start $LONG
    signal $name
    ended 0 "idle, SIG$name"
    echo "idle, SIG$name: exit 0 in $took ms"
done

# A request in hand: a new connection is refused, the request still gets its whole response, and the server exits 0
# then, not after stop_timeout.
start $LONG
hold
signal TERM
stops "the signal"
go
receive 3
exec 3<&-
whole held "in hand"
ended 0 "in hand"
echo "in hand: a refused connection, then the whole response, and exit 0 in $took ms"

# A handler that never ends: the response is cut once stop_timeout has run out, and the server exits 0. How long
# it took, no less than this stop_timeout and less than the default of 5 s, is read from the server's own count, which
# has none of the test's delays.
start 500
hold
signal TERM
receive 3
exec 3<&-
ended 0 "past the deadline"
[ -z "$response" ] || fail "past the deadline: a response came: $response"
counted=$(sed -n 's/^stopped in \([0-9]*\) ms, cut 1$/\1/p' "$tmp/err")
[ -n "$counted" ] || fail "past the deadline: the server didn't say that it cut one connection"
[ "$counted" -ge 500 ] && [ "$counted" -lt 4000 ] || fail "past the deadline: the server took $counted ms"
echo "past the deadline: cut, and exit 0, $counted ms after the signal"

# A second signal while stopping ends it, with 143, as SIGTERM's default action would have.
start $LONG
hold
signal TERM
stops "the signal"
signal TERM
ended 143 "a second signal"
exec 3<&-
logged "keratine: SIGTERM came again while stopping; ending at once" "a second signal"
echo "a second signal: exit 143 in $took ms"

# ---- A drain (#62): every run above had none, which is the default.

# During the drain, a new connection and a request in hand are served with Connection: close, whatever they ask for.
# A second signal ends the drain and stops, with nothing left in hand.
start $LONG $LONG
hold
signal TERM
drains
state
whole draining "draining, a new connection"
go
receive 3
exec 3<&-
whole held "draining, in hand"
state
whole draining "draining, a later connection"
signal INT
ended 0 "a second signal while draining"
logged "keratine: SIGTERM came; draining for $LONG ms, then stopping within $LONG ms" "draining"
logged "keratine: SIGINT came again while draining; stopping within $LONG ms" "a second signal while draining"
echo "draining: connections answered with Connection: close, and after a second signal exit 0 in $took ms"

# A drain that ends by itself: new connections are taken for all of it and refused after it, and a request that is
# still in hand then gets its whole response, as without a drain.
start $LONG 1500
hold
signal TERM
stops "the drain"
drained=$(( $(now_millis) - began ))
[ "$drained" -ge 1500 ] || fail "a drain of 1500 ms: a new connection was refused after $drained ms"
go
receive 3
exec 3<&-
whole held "after the drain"
ended 0 "after the drain"
echo "a drain of 1500 ms: a connection refused after $drained ms, then the whole response, and exit 0"

# An HTTP/2 connection with prior knowledge and a stream open at the signal: the first GOAWAY, for stream 2^31 - 1,
# comes while the stream's handler is held, and its answer after it. A stream that the client opens then, as one on its
# way would come, is answered too, and the second GOAWAY names it when a second signal ends the drain. The requests'
# HEADERS are HPACK's static entries for GET and http, and :path and :authority as literals with indexed names (RFC
# 7541, C.2.2). GOAWAY: a length of 8, type 7, no flags, stream 0, then the last stream and NO_ERROR. DATA: the body,
# ending its stream.
goaway="000008""07""00""00000000"
soon="$goaway""7fffffff""00000000"
last="$goaway""00000003""00000000"
first="000004""00""01""00000001""68656c64"
second="000008""00""01""00000003""647261696e696e67"
came() {
    frames=$(od -An -v -tx1 "$tmp/frames" | tr -d ' \n')
    case "$frames" in *"$1"*) return 0 ;; *) return 1 ;; esac
}
start $LONG $LONG
exec 3<>"/dev/tcp/127.0.0.1/$port" || fail "cannot connect"
cat <&3 > "$tmp/frames" 2>/dev/null &
reader=$!
printf 'PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n\x00\x00\x00\x04\x00\x00\x00\x00\x00' >&3
printf '\x00\x00\x0c\x01\x05\x00\x00\x00\x01\x82\x86\x04\x05/held\x01\x01x' >&3
held
signal TERM
await "http/2: no GOAWAY for stream 2^31 - 1 while its stream was in hand" came "$soon"
go
await "http/2: no answer to the stream in hand" came "$first"
printf '\x00\x00\x0d\x01\x05\x00\x00\x00\x03\x82\x86\x04\x06/state\x01\x01x' >&3
await "http/2: no answer to a stream on its way" came "$second"
signal TERM
hung_up() { ! kill -0 "$reader" 2>/dev/null; }
await "http/2: the connection wasn't closed" hung_up
exec 3<&-
came ""
case "$frames" in
    *"$soon"*"01040000000188"*"$first"*"01040000000388"*"$second"*"$last"*) ;;
    *) fail "http/2: not GOAWAY, the two answers, then the last GOAWAY: $frames" ;;
esac
ended 0 "http/2"
echo "http/2: GOAWAY for 2^31 - 1, two whole answers, GOAWAY for stream 3 and the close, and exit 0"

# A third signal, after one that ended the drain and while a request is in hand, ends the process, as #56's second does.
start $LONG $LONG
hold
signal TERM
drains
signal TERM
stops "the second signal"
signal TERM
ended 143 "a third signal"
exec 3<&-
logged "keratine: SIGTERM came again while stopping; ending at once" "a third signal"
echo "a third signal: exit 143 in $took ms"
