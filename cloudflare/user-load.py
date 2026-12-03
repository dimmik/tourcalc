#!/usr/bin/env python3
"""People using one tour at once, as the app does it - to see how fast the Worker answers and
whether anything breaks. See README.md, "Нагрузка: люди в одном туре".

    python3 -u cloudflare/user-load.py https://tc-cf-beta.dimmik.org <file with the master key> \
        [--users 10] [--minutes 60] [--think 90] [--poll 10] [--burst-every 10] [--out result.json]

Makes a tour of its own under a fresh access code (as the administrator - the first tour of a
code needs one), then each "person" is a thread with its own connection, like a browser:

* opens the app: the page, `/api/Info/version`, a token for the code, the list, the tour;
* every `--poll` seconds asks `/state` (the client's default is 10 s) and fetches the tour when
  it changed;
* now and then (on average every `--think` seconds) adds a spending - mostly - or changes or
  removes one of their own: the whole tour goes back with `PATCH`, and a 409 (somebody saved in
  between) is answered the way the client does - fetch, apply the change again, send again;
* sometimes looks at the versions or the list;
* every `--burst-every` minutes everybody adds a spending in the same second (the bill after
  dinner).

At the end it checks that the tour holds exactly the spendings that were confirmed - nothing lost,
nothing twice - and prints the time per kind of request (p50 / p95 / p99 / max) and every
non-2xx answer. A line of progress a minute. The tour stays on the Worker (`--delete` removes it).
"""
import argparse, collections, hashlib, http.client, json, os, random, string, sys, threading, time, urllib.parse
from datetime import datetime, timezone

HERE = os.path.dirname(os.path.abspath(__file__))
UA = "tourcalc-user-load"  # Cloudflare turns away Python-urllib (403)
NAMES = ["Anna", "Boris", "Vera", "Gleb", "Dasha", "Egor", "Zhenya", "Ilya", "Kira", "Lev",
         "Masha", "Nik", "Olya", "Petr", "Rita", "Sasha", "Tanya", "Ulyana", "Fedor", "Yana"]


def gid(n=7):
    return "".join(random.choice(string.ascii_lowercase + string.digits) for _ in range(n))


def now_iso():
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%f")[:-3] + "Z"


class Stats:
    def __init__(self):
        self.lock = threading.Lock()
        self.times = collections.defaultdict(list)    # kind -> [ms]
        self.recent = collections.defaultdict(list)   # the same, since the last progress line
        self.status = collections.Counter()           # (kind, status)
        self.odd = []                                 # (time, kind, status, text)
        self.events = collections.Counter()           # conflicts, retries, gave up, ...

    def add(self, kind, ms, status, text=""):
        with self.lock:
            self.times[kind].append(ms)
            self.recent[kind].append(ms)
            self.status[(kind, status)] += 1
            if not (200 <= status < 300 or (kind == "save" and status == 409)):
                self.odd.append((time.strftime("%H:%M:%S"), kind, status, text[:160]))

    def count(self, what):
        with self.lock:
            self.events[what] += 1


def pct(v, p):
    v = sorted(v)
    return v[min(len(v) - 1, int(len(v) * p))] if v else 0


class Client:
    """One browser: one keep-alive connection, its own token."""

    def __init__(self, base, stats):
        u = urllib.parse.urlparse(base)
        self.host, self.stats, self.token, self.conn = u.netloc, stats, None, None

    def call(self, kind, method, path, body=None, auth=True):
        headers = {"User-Agent": UA, "Accept": "*/*"}
        if auth and self.token:
            headers["Authorization"] = f"bearer {self.token}"
        if body is not None:
            body = body if isinstance(body, bytes) else json.dumps(body).encode()
            headers["Content-Type"] = "application/json"
        for attempt in range(2):
            began = time.perf_counter()
            try:
                if self.conn is None:
                    self.conn = http.client.HTTPSConnection(self.host, timeout=60)
                self.conn.request(method, path, body=body, headers=headers)
                r = self.conn.getresponse()
                data = r.read()
                ms = (time.perf_counter() - began) * 1000
                self.stats.add(kind, ms, r.status, "" if r.status < 300 else data.decode(errors="replace"))
                return r.status, data
            except (http.client.HTTPException, OSError) as e:
                # A keep-alive connection the far end closed: once more on a new one.
                self.conn = None
                if attempt == 1:
                    self.stats.add(kind, (time.perf_counter() - began) * 1000, 0, type(e).__name__)
                    return 0, b""


def person_like(base, name):
    p = json.loads(json.dumps(base))
    p.update({"Name": name, "Weight": 100, "GUID": gid(), "SpentInCents": 0, "ReceivedInCents": 0,
              "SpentSendingInfo": [], "ReceivedSendingInfo": [], "DateCreated": now_iso()})
    return p


def spending_like(base, who, amount, note):
    s = json.loads(json.dumps(base))
    s.update({"FromGuid": who, "ToGuid": [], "AmountInCents": amount, "ToAll": True, "Weighted": True,
              "Description": note, "GUID": gid(), "SpendingDate": now_iso(), "DateCreated": now_iso(),
              "Planned": False, "IsDryRun": False, "Type": "Common", "Currency": None, "Currencies": []})
    return s


class Person(threading.Thread):
    def __init__(self, n, a, tour_id, code, me, ledger, stats, stop, burst):
        super().__init__(daemon=True)
        self.n, self.a, self.tour_id, self.code, self.me = n, a, tour_id, code, me
        self.ledger, self.stats, self.stop, self.burst = ledger, stats, stop, burst
        self.c = Client(a.url, stats)
        self.tour, self.state = None, None
        self.rng = random.Random(n)

    def fetch(self):
        s, d = self.c.call("tour", "GET", f"/api/Tour/{self.tour_id}")
        if s == 200:
            self.tour = json.loads(d)
            self.state = self.tour.get("StateGUID")
        return s

    def open_app(self):
        self.c.call("page", "GET", "/", auth=False)
        self.c.call("version", "GET", "/api/Info/version", auth=False)
        s, d = self.c.call("token", "GET", f"/api/Auth/token/code/{self.code}/md5", auth=False)
        if s == 200:
            self.c.token = d.decode().strip()
        self.c.call("list", "GET", "/api/Tour/all/suggested?from=0&count=200")
        self.fetch()

    def change(self, what):
        """Applies one change to the tour as it is now; returns it for the ledger, or None."""
        mine = [s for s in self.tour["Spendings"] if s["FromGuid"] == self.me
                and s["GUID"] in self.ledger.live]
        if what == "edit" and mine:
            s = self.rng.choice(mine)
            s["AmountInCents"] = self.rng.randint(100, 50000)
            return ("edit", s["GUID"], s["AmountInCents"])
        if what == "delete" and mine:
            s = self.rng.choice(mine)
            self.tour["Spendings"] = [x for x in self.tour["Spendings"] if x["GUID"] != s["GUID"]]
            return ("delete", s["GUID"], None)
        amount = self.rng.randint(100, 50000)
        s = spending_like(self.ledger.spending, self.me, amount, f"{NAMES[self.n % len(NAMES)]} #{self.rng.randint(1, 9999)}")
        self.tour["Spendings"].append(s)
        return ("add", s["GUID"], amount)

    def save(self, what):
        if self.tour is None and self.fetch() != 200:
            return
        op = self.change(what)
        for attempt in range(10):
            sent = self.tour.get("StateGUID")
            began = time.time()
            s, d = self.c.call("save", "PATCH", f"/api/Tour/{self.tour_id}", body=self.tour)
            if s == 200:
                self.ledger.confirm(op)
                if attempt:
                    self.stats.count(f"saved after {attempt} conflict(s)")
                # The client reads the new state at once, so its own save is not "someone else's".
                s2, d2 = self.c.call("state", "GET", f"/api/Tour/{self.tour_id}/state")
                if s2 == 200:
                    self.state = d2.decode().strip()
                    self.tour["StateGUID"] = self.state
                # Every confirmed save, to trace one that went missing: the state it was built
                # on and the one read right after.
                self.ledger.saves.append({"at": began, "who": self.n, "op": op[0], "guid": op[1], "sent": sent,
                                          "after": self.state if s2 == 200 else None, "spendings": len(self.tour["Spendings"])})
                return
            if s == 409:
                self.stats.count("conflict (409)")
                time.sleep(self.rng.uniform(0.05, 0.5))
                if self.fetch() != 200:
                    break
                # Apply the same change again on what the others saved.
                if op[0] == "add":
                    sp = spending_like(self.ledger.spending, self.me, op[2], "retry")
                    sp["GUID"] = op[1]
                    self.tour["Spendings"].append(sp)
                elif op[0] == "edit":
                    for x in self.tour["Spendings"]:
                        if x["GUID"] == op[1]:
                            x["AmountInCents"] = op[2]
                else:
                    self.tour["Spendings"] = [x for x in self.tour["Spendings"] if x["GUID"] != op[1]]
                continue
            self.stats.count(f"save failed: {s}")
            self.fetch()
            return
        self.stats.count("save gave up after 10 conflicts")
        # Drop the change, unlike the client, which keeps it queued: sent with the next save, it
        # would be in the tour without being in the ledger (the "extra" ones of 03.12).
        self.fetch()

    def run(self):
        time.sleep(self.rng.uniform(0, 5))
        self.open_app()
        next_poll = time.time() + self.a.poll
        next_act = time.time() + self.rng.expovariate(1 / self.a.think)
        seen_burst = self.burst[0]
        while not self.stop.is_set():
            t = time.time()
            if self.burst[0] != seen_burst:
                seen_burst = self.burst[0]
                self.save("add")
            if t >= next_poll:
                next_poll = t + self.a.poll
                s, d = self.c.call("state", "GET", f"/api/Tour/{self.tour_id}/state")
                if s == 200 and d.decode().strip() != self.state:
                    self.fetch()
            if t >= next_act:
                next_act = t + self.rng.expovariate(1 / self.a.think)
                r = self.rng.random()
                if r < 0.70:
                    self.save("add")
                elif r < 0.82:
                    self.save("edit")
                elif r < 0.87:
                    self.save("delete")
                elif r < 0.95:
                    self.c.call("versions", "GET", f"/api/Tour/{self.tour_id}/versions")
                else:
                    self.c.call("list", "GET", "/api/Tour/all/suggested?from=0&count=200")
                    self.fetch()
            self.stop.wait(0.2)


class Ledger:
    """What the server confirmed: the spendings there should be, and their amounts."""

    def __init__(self, spending):
        self.lock, self.live, self.spending = threading.Lock(), {}, spending
        self.adds = self.edits = self.deletes = 0
        self.saves = []  # list.append is atomic

    def confirm(self, op):
        kind, g, amount = op
        with self.lock:
            if kind == "delete":
                self.live.pop(g, None)
                self.deletes += 1
            else:
                self.live[g] = amount
                self.adds += kind == "add"
                self.edits += kind == "edit"


def main():
    p = argparse.ArgumentParser()
    p.add_argument("url")
    p.add_argument("key_file")
    p.add_argument("--users", type=int, default=10)
    p.add_argument("--minutes", type=float, default=60)
    p.add_argument("--think", type=float, default=90, help="mean seconds between one person's changes")
    p.add_argument("--poll", type=float, default=10)
    p.add_argument("--burst-every", type=float, default=10, help="minutes; 0 - none")
    p.add_argument("--out", default="")
    p.add_argument("--delete", action="store_true")
    a = p.parse_args()
    a.url = a.url.rstrip("/")
    stats = Stats()

    # The tour, under a code of its own, made by the administrator.
    admin = Client(a.url, stats)
    with open(a.key_file) as f:
        s, d = admin.call("admin token", "GET", "/api/Auth/token/admin/" + urllib.parse.quote(f.read().strip(), safe=""),
                          auth=False)
    if s != 200:
        sys.exit(f"admin token: {s}")
    admin.token = d.decode().strip()
    code = "loadtest-" + gid(10)
    code_md5 = hashlib.md5(code.encode()).hexdigest().upper()
    fixture = json.load(open(os.path.join(HERE, "..", "rust", "fixtures", "ltwdula.tour.json"), encoding="utf-8"))
    people = [person_like(fixture["Persons"][0], NAMES[k % len(NAMES)] + (str(k // len(NAMES)) if k >= len(NAMES) else ""))
              for k in range(a.users)]
    tour = dict(fixture, Id=None, Name=f"Load test {time.strftime('%d.%m %H:%M')} - {a.users} people",
                Persons=people, Spendings=[], IsVersion=False, VersionFor_Id=None, DateCreated=now_iso())
    s, d = admin.call("add tour", "POST", f"/api/Tour/add/{code}", body=tour)
    if s != 200:
        sys.exit(f"add tour: {s} {d[:200]!r}")
    tour_id = d.decode().strip().strip('"')
    print(f"tour {tour_id}, code {code}, {a.users} people, {a.minutes} min, think {a.think} s, poll {a.poll} s", flush=True)
    s, d = admin.call("storage", "GET", "/api/Info/storage")
    before = json.loads(d) if s == 200 else {}

    ledger = Ledger(fixture["Spendings"][0])
    stop, burst = threading.Event(), [0]
    people_t = [Person(k, a, tour_id, code_md5, people[k]["GUID"], ledger, stats, stop, burst) for k in range(a.users)]
    began = time.time()
    for t in people_t:
        t.start()
    last_burst = began
    while time.time() - began < a.minutes * 60:
        time.sleep(60 - (time.time() - began) % 60)
        el = time.time() - began
        if a.burst_every and el - (last_burst - began) >= a.burst_every * 60 - 1:
            burst[0] += 1
            last_burst = time.time()
        with stats.lock:
            rec = {k: v for k, v in stats.recent.items()}
            stats.recent = collections.defaultdict(list)
            n = sum(stats.status.values())
            bad = len(stats.odd)
            ev = dict(stats.events)
        line = ", ".join(f"{k} {len(v)}×{pct(v, .5):.0f}/{pct(v, .95):.0f}" for k, v in sorted(rec.items()))
        print(f"{time.strftime('%H:%M:%S')} {el / 60:4.1f} min: {n} requests, {bad} odd; last minute (count×p50/p95 ms): "
              f"{line}; {ev}; spendings {len(ledger.live)}", flush=True)
    stop.set()
    for t in people_t:
        t.join(timeout=90)

    # Nothing lost, nothing twice.
    s, d = admin.call("tour", "GET", f"/api/Tour/{tour_id}")
    final = json.loads(d)
    have = collections.Counter(x["GUID"] for x in final["Spendings"])
    amounts = {x["GUID"]: x["AmountInCents"] for x in final["Spendings"]}
    lost = [g for g in ledger.live if g not in have]
    extra = [g for g in have if g not in ledger.live]
    twice = [g for g, c in have.items() if c > 1]
    wrong = [g for g, v in ledger.live.items() if g in amounts and amounts[g] != v]
    s, d = admin.call("versions", "GET", f"/api/Tour/{tour_id}/versions")
    versions = len(json.loads(d).get("Tours", [])) if s == 200 else None
    s, d = admin.call("storage", "GET", "/api/Info/storage")
    after = json.loads(d) if s == 200 else {}

    print(f"\nconfirmed: {ledger.adds} added, {ledger.edits} changed, {ledger.deletes} removed -> {len(ledger.live)} spendings")
    print(f"in the tour: {len(final['Spendings'])}; lost {len(lost)}, extra {len(extra)}, twice {len(twice)}, "
          f"wrong amount {len(wrong)}; versions {versions}")
    # The soft lock: no two confirmed saves may have been built on the same state - if they
    # were, the second one wrote over the first.
    built_on = collections.Counter(x["sent"] for x in ledger.saves)
    same_base = {k: c for k, c in built_on.items() if c > 1}
    unchanged = [x for x in ledger.saves if x["after"] == x["sent"]]
    print(f"confirmed saves built on the same state: {len(same_base)}; saves after which the state did not change: {len(unchanged)}")
    for g in lost:
        for x in ledger.saves:
            if x["guid"] == g:
                print("  lost:", x, "- same base as", [y for y in ledger.saves if y["sent"] == x["sent"] and y is not x])
    print("events:", dict(stats.events))
    print(f"\n{'kind':<10} {'n':>6} {'p50':>6} {'p95':>6} {'p99':>6} {'max':>7}  statuses")
    for k, v in sorted(stats.times.items()):
        st = {s: c for (kk, s), c in stats.status.items() if kk == k}
        print(f"{k:<10} {len(v):>6} {pct(v, .5):>6.0f} {pct(v, .95):>6.0f} {pct(v, .99):>6.0f} {max(v):>7.0f}  {st}")
    total = sum(len(v) for v in stats.times.values())
    print(f"\n{total} requests in {(time.time() - began) / 60:.1f} min, {total / (time.time() - began):.2f}/s; "
          f"odd answers {len(stats.odd)}")
    for o in stats.odd[:30]:
        print("  ", *o)
    if a.out:
        with open(a.out, "w") as f:
            json.dump({"args": {k: v for k, v in vars(a).items() if k != "key_file"}, "tour": tour_id,
                       "times": stats.times, "status": {f"{k}|{s}": c for (k, s), c in stats.status.items()},
                       "odd": stats.odd, "events": stats.events, "ledger": [ledger.adds, ledger.edits, ledger.deletes],
                       "check": {"lost": lost, "extra": extra, "twice": twice, "wrong": wrong, "versions": versions},
                       "saves": ledger.saves,
                       "storage_before": before, "storage_after": after}, f)
    if a.delete:
        print("delete:", admin.call("delete", "DELETE", f"/api/Tour/{tour_id}")[0])
    sys.exit(1 if lost or extra or twice or wrong else 0)


if __name__ == "__main__":
    main()
