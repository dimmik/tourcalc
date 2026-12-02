#!/usr/bin/env python3
"""Writes `_headers` into the client's build: how long Cloudflare lets a browser keep each file.

    python3 asset-headers.py <dist>     (the Worker's build command runs it)

The server says this per answer (`tc_server::cache_for`); here the files are served without
the Worker, and `_headers` is how they get the same rule. A file named after its contents -
`tc-web-<hash>_bg.wasm`, `newui-<hash>.css` - may be kept for a year; everything else gets
Cloudflare's own `max-age=0, must-revalidate`, which is the server's `no-cache`. The names are
read from the build, so a file added to it is covered without editing this.
"""
import os, re, sys

dist = sys.argv[1]
# `tc_server::named_after_its_contents`: `<name>-<at least eight hex digits>[_bg].<extension>`.
HASHED = re.compile(r"-[0-9a-fA-F]{8,}(_bg)?\.[A-Za-z0-9]+$")

lines = []
for root, _, files in os.walk(dist):
    for name in sorted(files):
        if HASHED.search(name):
            path = "/" + os.path.relpath(os.path.join(root, name), dist).replace(os.sep, "/")
            lines += [path, "  Cache-Control: public, max-age=31536000, immutable"]
# Which build answered, as the server says on everything it serves.
lines += ["/*", f"  X-Tourcalc-Version: rust v {os.environ.get('BUILD_TYPE') or 'cloudflare'}"]
with open(os.path.join(dist, "_headers"), "w") as f:
    f.write("\n".join(lines) + "\n")
print(f"_headers: {(len(lines) - 2) // 2} file(s) kept for a year")
