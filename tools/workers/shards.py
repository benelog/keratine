#!/usr/bin/env python3
"""Counts the answers that each shard of a held server gives.

  shards.py PORT CONNECTIONS SECONDS SHARDS

The server is //keratine-core/bench:waiting, new, and SHARDS what it logged. The connections open one after another, and
the poller gives them to the shards in turn, so connection i is in shard i % SHARDS. Each asks for /wait?ms=100, again and
again.
"""
import select
import socket
import sys
import time

port, connections, seconds, shards = int(sys.argv[1]), int(sys.argv[2]), float(sys.argv[3]), int(sys.argv[4])
request = b"GET /wait?ms=100 HTTP/1.1\r\nHost: a\r\n\r\n"
waiting = select.epoll()
sockets, shard_of = {}, {}
for index in range(connections):
    client = socket.create_connection(("127.0.0.1", port))
    sockets[client.fileno()] = client
    shard_of[client.fileno()] = index % shards
    waiting.register(client, select.EPOLLIN)
time.sleep(0.5)
answers, unanswered = [0] * shards, set(sockets)
for client in sockets.values():
    client.sendall(request)
ends = time.time() + seconds
while time.time() < ends:
    for descriptor, _ in waiting.poll(0.1):
        answer = sockets[descriptor].recv(4096)
        if not answer.endswith(b"waited"):
            sys.exit(f"an answer of {answer[:60]}")
        answers[shard_of[descriptor]] += 1
        unanswered.discard(descriptor)
        sockets[descriptor].sendall(request)
print("answers of each shard:", answers)
print("connections of each shard that got none:", [sum(1 for each in unanswered if shard_of[each] == shard) for shard in range(shards)])
