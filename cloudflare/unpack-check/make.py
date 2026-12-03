#!/usr/bin/env python3
"""Three small archives shaped like GitHub's (`<repo>-<sha>/...`) for `unpack-check`: a path too
long for a tar header, written as pax (`x`) and as GNU (`L`), and one that fits ustar's prefix.
Into `data/` beside this file."""
import gzip, io, os, tarfile

d = os.path.join(os.path.dirname(os.path.abspath(__file__)), "data")
os.makedirs(d, exist_ok=True)
long = "v/" + "a" * 120 + "/" + "b" * 90          # 213 characters: needs pax or GNU
fits = "v/" + "c" * 60 + "/" + "d" * 90           # 153 characters: ustar's prefix and name
for fmt, name, mid in [(tarfile.PAX_FORMAT, "pax", long), (tarfile.GNU_FORMAT, "gnu", long), (tarfile.USTAR_FORMAT, "ustar", fits)]:
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w", format=fmt) as t:
        for p, body in [("t/short", b"x" * 700), (mid, b"y" * 1500), ("s", b"z")]:
            info = tarfile.TarInfo("repo-abc123/" + p)
            info.size = len(body)
            t.addfile(info, io.BytesIO(body))
    open(f"{d}/{name}.tar.gz", "wb").write(gzip.compress(buf.getvalue()))
print(f"made {d}/pax.tar.gz, gnu.tar.gz, ustar.tar.gz")
