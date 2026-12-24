"""One loopback request at a time. Keep only one block on each side of a comparison."""
import http.client
import json
import os
from pathlib import Path
import signal
import sys
import time

label, pid, port, put_host, get_host, string_host = sys.argv[1:]
proc = Path("/proc") / pid
block = bytes(range(256)) * 256
target = {"resource": "marketing", "key": "trial"}
signal.alarm(150)


def post(host, path, spec=None, *, upload=0, download=0):
    client = http.client.HTTPConnection("127.0.0.1", int(port), timeout=35)
    try:
        body = json.dumps(spec).encode() if not upload else None
        headers = {"Host": host, "X-VM-Stand-In-User": "wanda",
                   "X-VM-Stand-In-Groups": "file-writers",
                   "Content-Type": "application/json" if body else "application/octet-stream",
                   "Content-Length": str(upload or len(body))}
        client.request("POST", path, body, headers)
        for _ in range(upload // len(block)):
            client.send(block)
        response = client.getresponse()
        if response.status != 200:
            raise RuntimeError(response.status, response.read(512))
        if download:
            for _ in range(download // len(block)):
                if response.read(len(block)) != block:
                    raise ValueError("short or corrupt get")
            if response.read(1):
                raise ValueError("long get")
        else:
            return json.loads(response.read(8192))
    finally:
        client.close()


def put(size):
    reply = post(put_host, "/put-request-body?resource=marketing&key=trial", upload=size)
    if reply["answer"]["ok"]["size"] != size:
        raise ValueError(reply)


def get(size):
    post(get_host, "/serve", target, download=size)


def string_put(size):
    step = dict(target, key="string", body={"kind": "string", "parts": [["x", size]]})
    reply = post(string_host, "/run", {"steps": [step]})
    if reply["results"][0]["answer"]["ok"]["size"] != size:
        raise ValueError(reply)


def memory(field):
    for line in (proc / "status").read_text().splitlines():
        if line.startswith(field + ":"):
            return int(line.split()[1])
    raise RuntimeError(field)


cpu = []


def ticks():
    fields = (proc / "stat").read_text().rsplit(")", 1)[1].split()
    return int(fields[11]) + int(fields[12])


def timed(operation, size, count=1):
    before = ticks()
    start = time.monotonic()
    for _ in range(count):
        operation(size)
    elapsed = time.monotonic() - start
    cpu.append((ticks() - before) / os.sysconf("SC_CLK_TCK"))
    return round(elapsed, 6)


if ("libjemalloc" in (proc / "maps").read_text()) != (label == "jemalloc"):
    raise RuntimeError("unexpected allocator mapping")
put(len(block))
get(len(block))
string_put(1024)
row = [label, memory("VmRSS")]
for _ in range(3):
    row.append(timed(get, len(block), 100))
row.extend([timed(put, 2**30), timed(get, 2**30), memory("VmRSS")])
row.append(timed(string_put, 11_000_000, 4))
row.extend([memory("VmHWM"), memory("VmRSS")])
time.sleep(30)
row.append(memory("VmRSS"))
print(*row, *cpu, sep=",", flush=True)
