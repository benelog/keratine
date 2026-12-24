#!/bin/bash
# Runs example-todo under `ulimit -f` with a log file a few hundred bytes short of the limit, so that its request lines
# reach it (#77). Linux ends a process that writes a file at its size limit with SIGXFSZ, status 153, unless the signal
# is ignored, which Rattle's std can't do; kera-log's RollingFile drops the records that would pass the limit instead.
# The test sees it answer every request, keep the file within the limit, say on standard error that records were
# dropped, and exit 0 on SIGTERM.
set -u
todo="$1"
. "$(dirname "$0")/running.sh"
# In bash's 1024-byte blocks: 64 KiB, which the database and standard error stay well within.
blocks=64
limit=$((blocks * 1024))
log="$tmp/logs/todo.log"

# A log that an earlier run left 300 bytes short of the limit, in lines as long as a request's. They are written in one
# go, since a process for each line took up to 25 s of a busy machine (#191).
mkdir -p "$tmp/logs"
line="2026-12-21 00:00:00,000 INFO  [keratine-worker-0] keratine.request - GET /health 200 0 ms, from an earlier run"
yes "$line" | head -n $(((limit - 300) / (${#line} + 1))) >"$log"
before=$(stat -c %s "$log")

(ulimit -f "$blocks" && exec "$todo" --port 0 --workers 2 --db "$tmp/todo.db" --log "$log") >"$tmp/stdout" 2>"$tmp/stderr" &
pid=$!
listening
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

stop
