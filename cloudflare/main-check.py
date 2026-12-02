#!/usr/bin/env python3
"""What `tc-server`'s `main` adds around the router, checked on the Worker: cache headers,
`x-tourcalc-version`, CORS, text browsers sent to /t - and, with a file holding the master key,
that a panic in the object is a 504 instead of no answer at all.

    python3 cloudflare/main-check.py <base-url> [<file with the master key>]

Prints a line per check and ends with how many failed (the exit code too).
"""
import re, sys, time, urllib.error, urllib.request

BASE = sys.argv[1].rstrip("/")
KEY = open(sys.argv[2]).read().strip() if len(sys.argv) > 2 else None
UA = "tourcalc-main-check"  # Cloudflare turns away Python-urllib (403)
failed = 0


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *a, **k):
        return None


opener = urllib.request.build_opener(NoRedirect)


def call(path, method="GET", headers=None, timeout=60):
    req = urllib.request.Request(BASE + path, method=method, headers={"User-Agent": UA, **(headers or {})})
    try:
        with opener.open(req, timeout=timeout) as r:
            return r.status, r.headers, r.read().decode(errors="replace")
    except urllib.error.HTTPError as e:
        return e.code, e.headers, e.read().decode(errors="replace")


def check(what, ok, seen):
    global failed
    failed += not ok
    print(f"{'ok  ' if ok else 'FAIL'} {what}: {seen}", flush=True)


s, h, _ = call("/api/Info/version", headers={"Origin": "https://example.org"})
check("API: no-cache", h.get("Cache-Control") == "no-cache", h.get("Cache-Control"))
check("API: x-tourcalc-version", (h.get("x-tourcalc-version") or "").startswith("rust v "), h.get("x-tourcalc-version"))
check("API: origin mirrored, credentials", h.get("Access-Control-Allow-Origin") == "https://example.org"
      and h.get("Access-Control-Allow-Credentials") == "true",
      (h.get("Access-Control-Allow-Origin"), h.get("Access-Control-Allow-Credentials")))

s, h, _ = call("/api/Tour/x", "OPTIONS", {"Origin": "https://example.org", "Access-Control-Request-Method": "PUT",
                                          "Access-Control-Request-Headers": "authorization,content-type"})
check("preflight", s == 200 and "PUT" in (h.get("Access-Control-Allow-Methods") or "")
      and "authorization" in (h.get("Access-Control-Allow-Headers") or "").lower(),
      (s, h.get("Access-Control-Allow-Methods"), h.get("Access-Control-Allow-Headers")))

s, h, page = call("/")
check("page for a browser", s == 200 and (h.get("Content-Type") or "").startswith("text/html"), (s, h.get("Content-Type")))
wasm = re.search(r"tc-web-[0-9a-f]+_bg\.wasm", page)
if wasm:
    s, h, _ = call("/" + wasm.group(0), "HEAD")
    check("hashed file kept a year", "immutable" in (h.get("Cache-Control") or ""), h.get("Cache-Control"))
s, h, _ = call("/manifest.json", "HEAD")
check("other files revalidated", "max-age=0" in (h.get("Cache-Control") or "") or h.get("Cache-Control") == "no-cache",
      h.get("Cache-Control"))
s, h, _ = call("/favicon.svg", "HEAD")
check("static file: x-tourcalc-version", (h.get("x-tourcalc-version") or "").startswith("rust v "), h.get("x-tourcalc-version"))

for path, where in [("/", "/t"), ("/goto/AB12/cd34", "/t/goto/AB12/cd34"), ("/tour/abc/persons", "/t/abc/people")]:
    s, h, _ = call(path, headers={"User-Agent": "Lynx/2.9.0 libwww-FM/2.14"})
    check(f"lynx at {path}", s == 307 and (h.get("Location") or "").endswith(where), (s, h.get("Location")))
s, h, _ = call("/t", headers={"User-Agent": "Lynx/2.9.0 libwww-FM/2.14"})
# The text pages' own answer - 200, or 303 to /t/login without a session - not the 307 above.
check("lynx at /t stays", s in (200, 303) and (h.get("Location") or "/t").startswith(("/t", BASE + "/t")),
      (s, h.get("Location")))

if KEY:
    began = time.time()
    s, h, text = call("/crash?panic", "POST", {"X-Master-Key": KEY}, timeout=90)
    took = time.time() - began
    check("panic: answered", s == 504 and took < 60, (s, f"{took:.1f} s", text[:60]))
    began = time.time()
    s, h, _ = call("/api/Info/version")
    check("after the panic: answers", s == 200, (s, f"{time.time() - began:.1f} s"))

print(f"{failed} failed")
sys.exit(failed)
