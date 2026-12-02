#!/usr/bin/env python3
"""A seed file (from `prod-export.py`) into a Worker, and a check that the Worker gives every
tour and version back exactly as the file has it.

    python3 cloudflare/prod-move.py seed    <worker base> <master key file> <export.json>
    python3 cloudflare/prod-move.py compare <worker base> <master key file> <export.json>

`seed` sends the file to `POST /seed` (open only where `TEST_ROUTES` is) in parts of ≈ 3 MB,
each tour together with its versions. `compare` reads every document back with an admin token
(`/api/Tour/<id>`, eight at a time) and compares it with the file as JSON; it prints ids and the
names of the fields that differ, never their contents - the tours are people's data. Exit code:
the number of documents missing or different.
"""
import concurrent.futures, json, sys, time, urllib.parse, urllib.request

WHAT, BASE, KEY, FILE = sys.argv[1], sys.argv[2].rstrip("/"), open(sys.argv[3]).read().strip(), sys.argv[4]
UA = "tourcalc-prod-move"  # Cloudflare turns away Python-urllib (403)


def call(path, method="GET", body=None, headers=None, timeout=120):
    req = urllib.request.Request(BASE + path, data=body, method=method, headers={"User-Agent": UA, **(headers or {})})
    for attempt in range(3):
        try:
            with urllib.request.urlopen(req, timeout=timeout) as r:
                return r.status, r.read().decode("utf-8")
        except urllib.error.HTTPError as e:
            if e.code < 500 or attempt == 2:
                return e.code, e.read().decode("utf-8", "replace")
        except Exception:
            if attempt == 2:
                raise
        time.sleep(2)


def field(d, name):
    return d[name] if name in d else d.get(name[0].lower() + name[1:])


docs = json.load(open(FILE, encoding="utf-8"))
tours = [d for d in docs if not field(d, "IsVersion")]
print(f"{FILE}: {len(tours)} tours, {len(docs) - len(tours)} versions, {len(json.dumps(docs)) / 1e6:.1f} MB", flush=True)

if WHAT == "seed":
    # A tour and its versions in one part: the file has each tour followed by its versions.
    groups, cur = [], []
    for d in docs:
        if not field(d, "IsVersion") and cur:
            groups.append(cur)
            cur = []
        cur.append(d)
    groups.append(cur)
    part, size, sent, began = [], 0, 0, time.time()
    for g in groups + [None]:
        if g is not None:
            part += g
            size += sum(len(json.dumps(d)) for d in g)
        if part and (g is None or size >= 3 << 20):
            t0 = time.time()
            body = json.dumps(part).encode()
            status, text = call("/seed", "POST", body, {"x-master-key": KEY, "content-type": "application/json"})
            if status != 200:
                raise SystemExit(f"seed answered {status}: {text[:200]}")
            sent += len(part)
            print(f"{sent}/{len(docs)}  {len(body) / 1e6:.1f} MB in {time.time() - t0:.1f} s -> {text}", flush=True)
            part, size = [], 0
    print(f"seeded in {time.time() - began:.0f} s", flush=True)

elif WHAT == "compare":
    status, token = call("/api/Auth/token/admin/" + urllib.parse.quote(KEY, safe=""))
    token = token.strip().strip('"')
    auth = {"Authorization": f"Bearer {token}"}

    def one(d):
        status, text = call(f"/api/Tour/{field(d, 'Id')}", headers=auth)
        if status != 200:
            return field(d, "Id"), f"answered {status}"
        got = json.loads(text)
        if got == d:
            return None
        keys = sorted(k for k in set(got) | set(d) if got.get(k) != d.get(k))
        return field(d, "Id"), "differs in " + ", ".join(keys)

    began, bad, done = time.time(), [], 0
    with concurrent.futures.ThreadPoolExecutor(8) as pool:
        for r in pool.map(one, docs):
            done += 1
            if r:
                bad.append(r)
            if done % 500 == 0:
                print(f"{done}/{len(docs)} compared, {len(bad)} different, {time.time() - began:.0f} s", flush=True)
    for tid, why in bad[:30]:
        print(f"  {tid}: {why}")
    status, storage = call("/api/Info/storage")
    print(f"compared {len(docs)} in {time.time() - began:.0f} s: {len(docs) - len(bad)} the same, {len(bad)} not; storage {storage}", flush=True)
    sys.exit(min(len(bad), 100))
else:
    raise SystemExit(__doc__)
