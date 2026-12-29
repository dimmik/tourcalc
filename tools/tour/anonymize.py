#!/usr/bin/env python3
"""A real tour made fit for the public repository: made-up names, no texts, new ids.

    tools/store/fetch-tours.py real.json <share link>        # the real tour, mode 600
    tools/tour/anonymize.py real.json out.json --id ringtop --name "What this tour is for"

The input is a tour object or what fetch-tours.py writes (a list: the tour, then its versions -
the tour is taken, versions are left out). Only the API's PascalCase shape (`Persons`, `Name`):
a camelCase tour (some seed files) stops with an error - its names would not be found, and the
check after would pass them through.

Keeps what a bug usually depends on: amounts, currencies, who pays for whom, categories
(`Type`), the menu. Replaces:
* people's names (Анна, Борис, ... in order) - in `Persons`, their `Metadata` and the menu;
  two people with the same name get the same made-up one, as in the real tour;
* spending descriptions -> «Трата 1», «Трата 2», ...;
* the tour's name (`--name`), `Id` (`--id`), `GUID`, `StateGUID`; `VersionComment` is cleared.

Then checks the result: no real name, no first three letters of one, no old id left. If any
is, nothing is written and it exits with 1 - look at what else carries text (dish names,
menu notes) and extend `scrub` below. Nothing of the tour is printed but counts.

To add the result to the test tours: append it to rust/fixtures/inmemory-tours.json and fix the
tour counts in rust/crates/tc-server/tests/api.rs.
"""
import argparse
import json
import re
import sys
import uuid

FAKE = ["Анна", "Борис", "Вера", "Глеб", "Дарья", "Егор", "Жанна", "Зоя", "Илья", "Кира",
        "Лев", "Мария", "Никита", "Ольга", "Пётр", "Роза", "Семён", "Таня", "Ульяна", "Фёдор"]


def scrub(t, names, new_id, new_name):
    for p in t.get("Persons") or []:
        p["Name"] = names[p["Name"]]
        md = p.get("Metadata") or ""
        # whole words, longest first: «Ян» must not change the inside of «Янина»
        for real in sorted(names, key=len, reverse=True):
            md = re.sub(rf"(?<!\w){re.escape(real)}(?!\w)", names[real], md)
        p["Metadata"] = md
    for i, s in enumerate(t.get("Spendings") or [], 1):
        s["Description"] = f"Трата {i}"
    menu = t.get("Menu") or {}
    for pu in menu.get("Purchases") or []:
        if pu.get("Who") in names:
            pu["Who"] = names[pu["Who"]]
    t["Name"] = new_name
    t["VersionComment"] = ""
    t["Id"] = new_id
    t["GUID"] = str(uuid.uuid4())
    t["StateGUID"] = str(uuid.uuid4())


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("src")
    ap.add_argument("out")
    ap.add_argument("--id", required=True)
    ap.add_argument("--name", required=True)
    a = ap.parse_args()

    t = json.load(open(a.src, encoding="utf-8"))
    if isinstance(t, list):
        t = next(x for x in t if not x.get("IsVersion"))
    if not isinstance(t, dict) or "Id" not in t or "Persons" not in t:
        sys.exit("not a tour in the API's shape (PascalCase `Id`, `Persons`): nothing written")
    real = list(dict.fromkeys(p["Name"] for p in t["Persons"]))
    if len(real) > len(FAKE):
        sys.exit(f"{len(real)} people, only {len(FAKE)} made-up names: add more to FAKE")
    old_id = t.get("Id")
    names = dict(zip(real, FAKE))
    scrub(t, names, a.id, a.name)

    s = json.dumps(t, ensure_ascii=False, indent=2)
    left = [r for r in real if r in s]
    # the made-up names themselves may share a prefix with a real one (Борис / Борислав)
    bare = s
    for f in FAKE:
        bare = bare.replace(f, "")
    prefixes = [r for r in real if len(r) >= 3 and re.search(re.escape(r[:3]), bare)]
    print(f"people {len(real)}, spendings {len(t.get('Spendings') or [])}; "
          f"real names left {len(left)}, 3-letter prefixes left {len(prefixes)}, "
          f"old id left {bool(old_id) and old_id in s}")
    if left or prefixes or (old_id and old_id in s):
        sys.exit("not written: something of the real tour is still in it")
    open(a.out, "w", encoding="utf-8").write(s)
    print("->", a.out)


if __name__ == "__main__":
    main()
