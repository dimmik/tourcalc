#!/usr/bin/env python3
"""Push from the Worker, without a browser: a tour of its own, two made-up subscriptions whose
endpoints answer as push services do - httpbin's 201 (delivered) and 410 (gone) - then a save.
The first must be counted as delivered and stay, the second must be forgotten. The tour is
deleted at the end.

    python3 cloudflare/push-check.py https://<worker> <file with the master key>

The subscription keys are made here (openssl): the notification is encrypted for them like
any other. What a phone then shows is beyond this - for that, subscribe in a browser.
"""
import base64, json, os, subprocess, sys, time, urllib.parse, urllib.request

BASE, KEY = sys.argv[1].rstrip("/"), open(sys.argv[2]).read().strip()
UA = "tourcalc-push-check"  # Cloudflare turns away Python-urllib (403)


def call(path, method="GET", body=None, token=None):
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(BASE + path, data=data, method=method, headers={"User-Agent": UA})
    if data is not None:
        req.add_header("Content-Type", "application/json")
    if token:
        req.add_header("Authorization", f"Bearer {token}")
    try:
        with urllib.request.urlopen(req, timeout=60) as r:
            return r.status, r.read().decode()
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode()


def b64(b):
    return base64.urlsafe_b64encode(b).decode().rstrip("=")


def subscription(endpoint):
    der = subprocess.run(["openssl", "ecparam", "-name", "prime256v1", "-genkey", "-noout", "-outform", "DER"],
                         check=True, capture_output=True).stdout
    j = der.index(b"\x03\x42\x00\x04") + 3
    return {"Url": endpoint, "P256dh": b64(der[j:j + 65]), "Auth": b64(os.urandom(16))}


status, token = call("/api/Auth/token/admin/" + urllib.parse.quote(KEY, safe=""))
assert status == 200, f"admin token: {status}"
token = token.strip().strip('"')
print("public key:", call("/api/Subscription/publickey")[1][:12] + "…")

status, made = call("/api/Tour/add/pushcheck", "POST", {"Name": "push check", "Persons": [], "Spendings": []}, token)
assert status == 200, f"add: {status} {made}"
tour_id = made.strip().strip('"')
print("tour:", tour_id)
delivered = subscription("https://httpbin.org/status/201")
gone = subscription("https://httpbin.org/status/410")
try:
    for s in (delivered, gone):
        print("subscribe:", call(f"/api/Subscription/subscribe/{tour_id}", "POST", s, token))
    before = json.loads(call("/api/Info/version")[1]).get("notifications") or {}
    status, text = call(f"/api/Tour/{tour_id}", token=token)
    tour = json.loads(text)
    tour["Name"] = "push check, renamed"
    print("save:", call(f"/api/Tour/{tour_id}", "PATCH", tour, token)[0])
    time.sleep(8)
    after = json.loads(call("/api/Info/version")[1]).get("notifications") or {}
    print("notifications before:", before)
    print("notifications after: ", after)
    still = {name: call(f"/api/Subscription/check/{tour_id}", "POST", s, token)[1]
             for name, s in (("201", delivered), ("410", gone))}
    print("still subscribed:", still)
    ok = still == {"201": "true", "410": "false"} and after.get("delivered", 0) > before.get("delivered", 0)
    print("OK" if ok else "NOT AS EXPECTED")
finally:
    # Unsubscribed first: once the tour is gone, nobody may touch its subscriptions.
    for s in (delivered, gone):
        call(f"/api/Subscription/unsubscribe/{tour_id}", "POST", s, token)
    print("delete:", call(f"/api/Tour/{tour_id}", "DELETE", token=token)[0])
