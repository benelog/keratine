#!/bin/bash
# Runs example-todo with standard error and its log file on /dev/full, whose every write fails with ENOSPC, as a full
# disk's does (#74): it has to answer requests meanwhile, and exit 0 on SIGTERM, not die of a panic in a message it
# couldn't write, as eprintln! made it with SIGILL and status 132. The server can't say its port on standard error,
# so running.sh reads it from /proc.
set -u
todo="$1"
. "$(dirname "$0")/running.sh"

"$todo" --port 0 --workers 2 --db "$tmp/todo.db" --log /dev/full 2>/dev/full &
pid=$!
listening

# Each request's line fails on the console and in the file, and kera-log's report of it fails too.
for path in /health /api/todos /health; do
    get "$path"
    case "$response" in
        "HTTP/1.1 200 OK"$'\r\n'*) ;;
        *) fail "$path: not answered: $response" ;;
    esac
done
echo "answered /health and /api/todos with every log write failing"

stop
