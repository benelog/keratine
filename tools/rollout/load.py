"""Sends GETs of one path from THREADS kept-alive connections for SECONDS, as a client of a real service does, and counts
each request that was not answered with a 200, by how it failed and whether its connection was new or reused.

A client here follows `Connection: close` and opens a new connection after it or after a failure, and never retries,
so that every failure the server or the platform caused is counted once. It prints one line a second, then the totals.

    python3 load.py HOST:PORT PATH SECONDS [THREADS]
"""

import http.client
import socket
import sys
import threading
import time

KINDS = [f"{kind}, {how}" for kind in ["refused", "closed before answer", "reset", "timeout", "status"] for how in ["new", "reused"]]


def worker(host, port, path, until, counts, lock):
    connection = None
    while time.monotonic() < until:
        new = connection is None
        if new:
            connection = http.client.HTTPConnection(host, port, timeout=5)
        kind = None
        try:
            connection.request("GET", path)
            response = connection.getresponse()
            response.read()
            if response.status != 200:
                kind = "status"
            if response.getheader("Connection", "").lower() == "close":
                connection.close()
                connection = None
        except ConnectionRefusedError:
            kind = "refused"
        except (http.client.RemoteDisconnected, BrokenPipeError):
            kind = "closed before answer"
        except ConnectionResetError:
            kind = "reset"
        except (socket.timeout, TimeoutError):
            kind = "timeout"
        except (OSError, http.client.HTTPException):
            kind = "reset"
        second = int(time.monotonic())
        with lock:
            row = counts.setdefault(second, {"ok": 0, "new": 0})
            if new:
                row["new"] += 1
            if kind is None:
                row["ok"] += 1
            else:
                key = f"{kind}, {'new' if new else 'reused'}"
                row[key] = row.get(key, 0) + 1
        if kind is not None and connection is not None:
            connection.close()
            connection = None
            time.sleep(0.01)


def main():
    if len(sys.argv) < 4:
        sys.exit("usage: load.py HOST:PORT PATH SECONDS [THREADS]")
    host, port = sys.argv[1].rsplit(":", 1)
    path = sys.argv[2]
    seconds = int(sys.argv[3])
    threads = int(sys.argv[4]) if len(sys.argv) > 4 else 20
    start = time.monotonic()
    until = start + seconds
    counts = {}
    lock = threading.Lock()
    workers = [threading.Thread(target=worker, args=(host, int(port), path, until, counts, lock)) for _ in range(threads)]
    for each in workers:
        each.start()
    shown = int(start)
    while any(each.is_alive() for each in workers):
        time.sleep(1)
        now = int(time.monotonic())
        with lock:
            for second in range(shown, now):
                row = counts.get(second, {})
                failed = {kind: row[kind] for kind in KINDS if row.get(kind)}
                print(f"{time.strftime('%H:%M:%S', time.localtime(time.time() - (time.monotonic() - second)))} "
                      f"ok {row.get('ok', 0)} new {row.get('new', 0)} {failed if failed else ''}", flush=True)
            shown = now
    for each in workers:
        each.join()
    total = {"ok": 0, "new": 0}
    for row in counts.values():
        for kind, count in row.items():
            total[kind] = total.get(kind, 0) + count
    failed = sum(total.get(kind, 0) for kind in KINDS)
    print(f"total: {total['ok']} answered, {failed} failed, {total['new']} connections opened; "
          + ", ".join(f"{kind} {total[kind]}" for kind in KINDS if total.get(kind)), flush=True)


if __name__ == "__main__":
    main()
