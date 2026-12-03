#!/usr/bin/env python3
"""A tour to try push on a phone with: made under a new access code, the way the app makes one
(`add`), and a share link to it. With the master key: only an administrator may open a new
code - everybody else may only add to one that has a tour already.

    python3 cloudflare/push-tour.py <base-url> <code> <file with the master key>

Prints the link `<base>/goto/<MD5 of the code>/<tour>`: open it on the phone, turn the bell on,
then change the tour from another device.
"""
import hashlib, json, sys, urllib.parse, urllib.request

BASE, CODE, KEY = sys.argv[1].rstrip("/"), sys.argv[2], open(sys.argv[3]).read().strip()
UA = "tourcalc-push-tour"  # Cloudflare turns away Python-urllib (403)


def call(path, method="GET", body=None, token=None):
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(BASE + path, data=data, method=method, headers={"User-Agent": UA})
    if data is not None:
        req.add_header("Content-Type", "application/json")
    if token:
        req.add_header("Authorization", f"Bearer {token}")
    with urllib.request.urlopen(req, timeout=60) as r:
        return r.read().decode()


md5 = hashlib.md5(CODE.encode()).hexdigest().upper()
token = call("/api/Auth/token/admin/" + urllib.parse.quote(KEY, safe="")).strip().strip('"')
tour = {"Name": "Проверка push", "Persons": [], "Spendings": []}
tour_id = call(f"/api/Tour/add/{urllib.parse.quote(CODE, safe='')}", "POST", tour, token).strip().strip('"')
print(f"{BASE}/goto/{md5}/{tour_id}")
