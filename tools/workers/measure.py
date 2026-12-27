#!/usr/bin/env python3
"""Loads a new server for each of several settings, one after the other, and prints what each run cost.

  measure.py PATH SECONDS CONNECTIONS SERVER_CPUS CLIENT_CPUS LOAD 'SERVER {}' VALUE...

  measure.py '/wait?ms=100' 10 1000 0-3 4-7 .../bench/load '.../bench/waiting 18203 {}' 32 256 1024

LOAD is //keratine-core/bench:load. The server's command takes each VALUE in place of {}, and its port has to be 18203, or
$PORT. A line has the rate, p50 and p99 in ms that LOAD prints, the server's
processor time a request, how many processors everything else on the machine took, which should be near 0, and the
server's resident memory before and after the load. Repeat it with the values in another order, since a laptop's
processors slow down as they get warm. $WARM seconds of the same load go first, uncounted, for a server whose pools fill as
they are used. A VALUE may hold several arguments, as '32 256'. A line of JSON for each run goes to the end of $RESULTS, if it is set.
"""
import json
import os
import re
import socket
import subprocess
import sys
import time

path, seconds, connections, server_cpus, client_cpus, load, command = sys.argv[1:8]
port = os.environ.get("PORT", "18203")


def status(pid):
    text = open(f"/proc/{pid}/status").read()
    return {key: int(re.search(rf"{key}:\s+(\d+)", text).group(1)) for key in ("VmRSS", "VmHWM", "Threads")}


def processor_seconds(pid):
    fields = open(f"/proc/{pid}/stat").read().rsplit(")", 1)[1].split()
    return (int(fields[11]) + int(fields[12])) / 100


def busy_seconds():
    fields = [int(field) for field in open("/proc/stat").readline().split()[1:9]]
    return (sum(fields) - fields[3] - fields[4]) / 100


for value in sys.argv[8:]:
    server = subprocess.Popen(["taskset", "-c", server_cpus, *command.replace("{}", value).split()], stdout=subprocess.DEVNULL)
    try:
        while True:
            if server.poll() is not None:
                sys.exit("the server ended")
            try:
                socket.create_connection(("127.0.0.1", int(port))).close()
                break
            except ConnectionRefusedError:
                time.sleep(0.05)
        time.sleep(1)
        idle = status(server.pid)
        if "WARM" in os.environ:
            subprocess.run(["taskset", "-c", client_cpus, load, f"127.0.0.1:{port}", path, os.environ["WARM"], connections, "0"], capture_output=True)
        used, busy, own, began = processor_seconds(server.pid), busy_seconds(), sum(os.times()[2:4]), time.time()
        out = subprocess.run(["taskset", "-c", client_cpus, load, f"127.0.0.1:{port}", path, seconds, connections, "0"], capture_output=True, text=True).stdout
        used = processor_seconds(server.pid) - used
        others = (busy_seconds() - busy - used - (sum(os.times()[2:4]) - own)) / (time.time() - began)
        after = status(server.pid)
        found = re.search(r"(\d+) requests, (\d+)/s, p50 ([\d.]+) ms, p99 ([\d.]+) ms, (\d+) failed", out)
        if not found:
            sys.exit(f"the load printed: {out}")
        run = dict(path=path, connections=int(connections), value=value, requests=int(found[1]), rate=int(found[2]), p50=float(found[3]), p99=float(found[4]), failed=int(found[5]), cpu_us=round(used * 1e6 / max(int(found[1]), 1), 1), others=round(others, 2), threads=after["Threads"], idle_kb=idle["VmRSS"], after_kb=after["VmRSS"], peak_kb=after["VmHWM"])
        print(*(f"{key}={each}" for key, each in run.items()), flush=True)
        if "RESULTS" in os.environ:
            with open(os.environ["RESULTS"], "a") as results:
                results.write(json.dumps(run) + "\n")
    finally:
        server.terminate()
        server.wait()
