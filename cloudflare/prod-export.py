#!/usr/bin/env python3
"""Every tour of a running server, with every version, as one seed file - read through the
server's own API with its master key, never through its database.

Runs where the server's env file is (on the droplet, next to prod), and the key never leaves
the script:

    bash beta-ssh.sh 'python3 - /root/config/tourcalc.env http://127.0.0.1:8080' \\
        < cloudflare/prod-export.py > prod.json 2> export.log

A Worker is read the same way from here, with its key file instead of the env file:

    python3 cloudflare/prod-export.py /home/ad/tourcalc/cf-masterkey https://tc-cf.dimmik.org > prod.json

The JSON array goes to stdout - each tour, then its versions, the shape `tc-server import` and
the Worker's `/seed` read - written as it is fetched; progress goes to stderr. The tours are
people's data: the file belongs outside the repository.

A version comes from `/api/Tour/<version id>`: the versions list leaves people and spendings
out.
"""
import json, sys, time, urllib.parse, urllib.request

ENV, BASE = sys.argv[1], sys.argv[2].rstrip("/")
text = open(ENV).read()
key = ""
for line in text.splitlines():
    if line.startswith("MasterKey="):
        key = line.split("=", 1)[1].strip().strip('"')
# A file with the key alone (a Worker's, e.g. cf-masterkey) is the key.
if not key and "MasterKey" not in text and "\n" not in text.strip():
    key = text.strip()
del text
if not key:
    raise SystemExit("no MasterKey line")


def get(path, token=None):
    req = urllib.request.Request(BASE + path, headers={"User-Agent": "tourcalc-prod-export"})
    if token:
        req.add_header("Authorization", f"Bearer {token}")
    for attempt in range(3):
        try:
            with urllib.request.urlopen(req, timeout=120) as r:
                return r.read().decode("utf-8")
        except Exception as e:
            if attempt == 2:
                raise
            print(f"retry {path}: {type(e).__name__}", file=sys.stderr, flush=True)
            time.sleep(2)


def field(d, name):
    return d[name] if name in d else d.get(name[0].lower() + name[1:])


def pages(path, token):
    start = 0
    while True:
        page = json.loads(get(f"{path}{'&' if '?' in path else '?'}from={start}&count=50", token))
        items = field(page, "Tours") or []
        yield from items
        start += len(items)
        if not items or start >= (field(page, "TotalCount") or 0):
            return


token = get("/api/Auth/token/admin/" + urllib.parse.quote(key, safe="")).strip().strip('"')
del key
began = time.time()
ids = [field(t, "Id") for t in pages("/api/Tour/all/suggested", token)]
print(f"{len(ids)} tours", file=sys.stderr, flush=True)

out, first, versions, last = sys.stdout, True, 0, time.time()
out.write("[")
for n, tid in enumerate(ids, 1):
    docs = [get(f"/api/Tour/{tid}", token)]
    for v in pages(f"/api/Tour/{tid}/versions", token):
        docs.append(get(f"/api/Tour/{field(v, 'Id')}", token))
    versions += len(docs) - 1
    for d in docs:
        out.write(("" if first else ",\n") + d)
        first = False
    if time.time() - last > 20 or n == len(ids):
        print(f"{n}/{len(ids)} tours, {versions} versions, {time.time() - began:.0f} s", file=sys.stderr, flush=True)
        last = time.time()
out.write("]\n")
out.flush()
print(f"done: {len(ids)} tours, {versions} versions in {time.time() - began:.0f} s", file=sys.stderr, flush=True)
