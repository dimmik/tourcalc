#!/usr/bin/env python3
"""Fills a Worker with made-up tours and versions, as many as prod has and more - to see that
the object holds them (memory, start, commits). See README.md, "Объём прода".

    python3 cloudflare/load-test.py https://<worker> <file with the master key> [--tours 100] [--versions 5000]

Made from the fixtures in rust/fixtures: mostly small tours (≈ 8 KB of JSON), a few big ones
(≈ 300 KB), every version a copy of its tour - so ≈ 70 MB in all, more than prod's 54 MB on
02.10.2026 (4406 versions of 111 tours). Everything under one access code, `loadtest` (its
MD5), so that the tours can be opened in the app. Sent to `POST /seed` in parts of ≈ 3 MB:
the object reads each part whole.

Use it on an object of its own (`STORE_OBJECT`) writing to a branch of its own
(`GITHUB_BRANCH`): the made-up tours are written to the branch like any others.
"""
import argparse, hashlib, json, os, random, string, sys, time, urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
FIXTURES = os.path.join(HERE, "..", "rust", "fixtures")
SMALL = ["ltwdula", "ot5sbhq", "urihz2y"]
BIG = ["zscph2y", "hs3huvy"]
CODE = hashlib.md5(b"loadtest").hexdigest().upper()  # as the server writes it


def rid(n=12):
    return "".join(random.choice(string.ascii_lowercase + string.digits) for _ in range(n))


def fixture(name):
    with open(os.path.join(FIXTURES, f"{name}.tour.json"), encoding="utf-8") as f:
        return json.load(f)


def made(tours, versions, big):
    """The tours and their versions, `big` of them made from the big fixtures (with fewer
    versions each, so that the total stays near prod's)."""
    random.seed(1)
    small_t, big_t = [fixture(n) for n in SMALL], [fixture(n) for n in BIG]
    per_big = max(1, versions // tours // 2)
    left = versions - big * per_big
    per_small = [left // (tours - big) + (1 if k < left % (tours - big) else 0) for k in range(tours - big)]
    out = []
    for k in range(tours):
        is_big = k < big
        base = big_t[k % len(big_t)] if is_big else small_t[k % len(small_t)]
        t = json.loads(json.dumps(base))
        t.update({"Id": rid(), "Name": f"Load test {k + 1}" + (" (big)" if is_big else ""), "AccessCodeMD5": CODE,
                  "IsVersion": False, "VersionFor_Id": None, "DateCreated": f"2026-{1 + k % 12:02}-{1 + k % 28:02}T10:00:00Z"})
        n = per_big if is_big else per_small[k - big]
        for v in range(n):
            ver = json.loads(json.dumps(t))
            ver.update({"Id": rid(), "IsVersion": True, "VersionFor_Id": t["Id"],
                        "DateVersioned": f"2026-11-{1 + v % 28:02}T{v % 24:02}:{v % 60:02}:00Z",
                        "VersionComment": f"made-up version {v + 1}"})
            out.append(ver)
        out.append(t)
    return out


def send(url, key, part):
    body = json.dumps(part).encode()
    req = urllib.request.Request(url.rstrip("/") + "/seed", data=body, method="POST",
                                 headers={"x-master-key": key, "content-type": "application/json",
                                          # Cloudflare turns away Python-urllib (403).
                                          "user-agent": "tourcalc-load-test"})
    with urllib.request.urlopen(req, timeout=120) as r:
        return json.load(r), len(body)


def main():
    p = argparse.ArgumentParser()
    p.add_argument("url")
    p.add_argument("key_file")
    p.add_argument("--tours", type=int, default=100)
    p.add_argument("--versions", type=int, default=5000)
    p.add_argument("--big", type=int, default=5)
    p.add_argument("--part-bytes", type=int, default=3 << 20)
    a = p.parse_args()
    key = open(a.key_file).read().strip()
    docs = made(a.tours, a.versions, a.big)
    total = sum(len(json.dumps(d)) for d in docs)
    print(f"{len(docs)} documents, {total / 1e6:.1f} MB of JSON", flush=True)
    part, size, sent, began = [], 0, 0, time.time()
    for d in docs + [None]:
        if d is not None:
            part.append(d)
            size += len(json.dumps(d))
        if part and (d is None or size >= a.part_bytes):
            t0 = time.time()
            answer, n = send(a.url, key, part)
            sent += len(part)
            print(f"{sent}/{len(docs)}  part {n / 1e6:.1f} MB in {time.time() - t0:.1f} s -> {answer}", flush=True)
            part, size = [], 0
    print(f"done in {time.time() - began:.0f} s", flush=True)


if __name__ == "__main__":
    sys.exit(main())
