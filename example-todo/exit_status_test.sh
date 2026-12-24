#!/bin/bash
# Starts example-todo so that it can't serve, and reads its exit status and where its message goes (#175): 2 for settings
# that it can't run with, on standard error alone, and 1 for a start that failed, in the log file too, which main flushes
# before it exits. What fails here fails for root as well: a port that a first copy holds, and files that aren't there.
set -u
todo="$1"
. "$(dirname "$0")/running.sh"

# run ARGS: runs the program to its end, and sets status. One that serves after all is ended after 20 s, with 124.
run() {
    rm -f "$tmp/todo.log"
    timeout -k 10 20 "$todo" --log "$tmp/todo.log" --db "$tmp/todo.db" --port 0 "$@" >/dev/null 2>"$tmp/stderr"
    status=$?
}

# refuses MESSAGE ARGS: it exits 2, with a line that starts with MESSAGE on standard error and nothing in the log file.
refuses() {
    local message="$1"
    shift
    run "$@"
    [ "$status" -eq 2 ] || fail "$message: exit status $status, not 2"
    [[ $'\n'$(cat "$tmp/stderr") == *$'\n'"$message"* ]] || fail "$message: not on standard error"
    [ ! -s "$tmp/todo.log" ] || fail "$message: the log file isn't empty: $(cat "$tmp/todo.log")"
    echo "exit 2: $(cat "$tmp/stderr")"
}

# fails_to_start MESSAGE ARGS: it exits 1, with an ERROR record that starts with MESSAGE in the log file, and the same
# line on standard error.
fails_to_start() {
    local message="$1" record
    shift
    run "$@"
    [ "$status" -eq 1 ] || fail "$message: exit status $status, not 1"
    record=$(grep " ERROR " "$tmp/todo.log" 2>/dev/null)
    [[ "$record" == *" - $message"* ]] || fail "$message: not in the log file, which has: $(cat "$tmp/todo.log" 2>&1)"
    [[ $'\n'$(cat "$tmp/stderr") == *$'\n'"$message"* ]] || fail "$message: not on standard error"
    echo "exit 1: $record"
}

refuses "unknown or incomplete option: --prot" --prot 8080
refuses "not a port: 80a" --port 80a
refuses "cannot trace: " --otel collector:4000
TODO_LOG=loud refuses "cannot log: "

fails_to_start "cannot open the database: " --db "$tmp/missing/todo.db"
fails_to_start "cannot serve HTTPS: cannot read $tmp/missing.pem" --cert "$tmp/missing.pem" --key "$tmp/missing.key"

"$todo" --port 0 --db "$tmp/first.db" --log "$tmp/first.log" >/dev/null 2>"$tmp/first.stderr" &
pid=$!
listening
fails_to_start "cannot start: cannot listen on 0.0.0.0:$port: " --port "$port"
stop
