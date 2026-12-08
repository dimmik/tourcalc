# Tourcalc

Keeps track of who paid for what on a trip, and works out who owes whom at the end —
with as few payments as possible.

People have weights, so a child can count for half an adult; somebody can pay on behalf
of others and settle for the whole family; expenses can be shared by everyone or by a
few; and a tour can be kept in several currencies.

Self-hosted: one container, one config file.

## Three ways to use it

All of them are the same data and the same arithmetic — they differ only in how much
room they take.

| | |
|---|---|
| **Full** | The default web interface. Cards, avatars, charts. |
| **Mini** | The same thing drawn one line per person and per expense — for a small screen, an old phone, or a terminal browser like carbonyl. Switch in the header. |
| **Text** (`/t`) | Server-rendered HTML with no JavaScript at all, for lynx, w3m and friends. A known text browser is sent there automatically; everyone else gets a link from the `<noscript>` block. |

## Quick start

```
docker run -d -p 127.0.0.1:8080:8080 \
  --env-file ./tourcalc.env \
  --name tourcalc \
  ghcr.io/dimmik/tourcalc:latest
```

(`podman run` works the same way.) The container listens on port 8080, as a user that is
not root — which is why it is 8080 and not 80.

`latest` is whatever branch `prod` builds.

The smallest `tourcalc.env` that does something useful:

```
MasterKey=change-me
StorageType=InMemory
AuthPrivateECDSAKey=rczPGwhweUcW9JjQPLoV/xHE9/ennHbwpAUpwkBmbHE=
```

**Generate your own `AuthPrivateECDSAKey`** — it signs the login tokens, and anybody who
knows yours can mint them:

```
openssl rand -base64 32
```

With MongoDB instead, so the data survives a restart:

```
MasterKey=change-me
StorageType=MongoDb
MongoDbUrl=your-cluster.mongodb.net
MongoDbUsername=mongo
MongoDbPassword=...
AuthPrivateECDSAKey=...
```

## Logging in

There are no user accounts. A **tour belongs to an access code**, and anyone who knows
the code sees the tours filed under it — so a code is what you share with the people on
the trip.

- On the login page, type the access code. Any code you like; the first tour under it
  has to be created by an admin.
- To log in as admin, type `admin:` followed by your `MasterKey` — for example
  `admin:change-me`.

Admin is needed to create the first tour under a new code and to delete the last one;
everything else is open to whoever has the code.

Sharing a tour is easier than dictating a code: the app produces a link that logs the
reader in and opens the tour.

## Configuration

Everything is read from environment variables (or `appsettings.json`). Nothing below is
required except where it says so.

### Storage

| Setting | Default | |
|---|---|---|
| `StorageType` | `InMemory` | `InMemory`, `MongoDb` or `GitHub`. Anything else is treated as `InMemory`. |
| `InMemoryFileName` | `rust/fixtures/inmemory-tours.json` | Seed data for `InMemory`, relative to the working directory. The image sets `/app/seed/inmemory-tours.json`, the repository's test tours. |
| `MongoDbUrl`, `MongoDbUsername`, `MongoDbPassword` | — | Required for `MongoDb`. |
| `GitHubRepo` | — | `GitHub` only, required: `owner/name` of the repository the tours go to. `memory` — a repository inside the server, for trying it out with no repository and no token: gone when the server stops. |
| `GitHubToken` | — | Required: a fine-grained token with *Contents: write* on that repository only. |
| `GitHubStoreKey` | — | Required: base64, 32 bytes (`openssl rand -base64 32`) — encrypts the files. **Lose it and the tours are lost; leak it and the whole history is readable.** |
| `GitHubBranch` | `main` | The branch to write to. It must exist: make the repository with a README. |
| `GitHubFlushSeconds` | `10` | How long a change waits in memory before it is committed, with the others. |
| `GitHubCacheDir` | `github-cache` | The same encrypted files on disk: what memory has no room for, and a restart without downloading everything. Put it on a volume. |
| `GitHubMemoryMB` | `32` | The ceiling for tours held in memory (a 65-expense trip for ten is about 0.65 MB). |

**`InMemory` keeps nothing.** It reads the seed file at startup and holds everything in
RAM: restart the container and the trips are gone. It is meant for trying the app out,
not for a real trip.

**`GitHub` is an experiment** (`rust/github-store.md`): the tours live in a GitHub
repository — a public one will do — each in a file of its own, encrypted
(XChaCha20-Poly1305), under a name that says nothing. Reading never waits for GitHub;
changes are committed in a batch every `GitHubFlushSeconds`, and the rest when the server
stops — a crash loses at most that much. What an outsider still sees: how many tours there
are, roughly how big, and when they change.

### Access

| Setting | Default | |
|---|---|---|
| `AuthPrivateECDSAKey` | — | **Set this.** Base64, 32 bytes, signs the login tokens. |
| `MasterKey` | — | The admin password. |
| `TokenValidTimeInMinutes` | 259200 (180 days) | How long a login lasts. |
| `MaxCountOfToursPerCode` | `-1` | Caps how many tours one access code may hold; `-1` is no limit. |

### Text interface

| Setting | Default | |
|---|---|---|
| `TextBrowserRedirectEnabled` | `true` | Send known text browsers to `/t`. |
| `TextBrowserAgents` | `lynx;w3m;links` | Matched as case-insensitive substrings of the user agent. |

Turning the redirect off does not remove `/t` — it is still there to be typed, and the
`<noscript>` block still offers it to any browser that cannot run the app.

### Push notifications (optional)

| Setting | |
|---|---|
| `PushNotificationPublicKey`, `PushNotificationPrivateKey`, `PushNotificationMailto` | VAPID keys for browser notifications. |

### Odds and ends

| Setting | Default | |
|---|---|---|
| `TourVersioning` | `true` | Keep a version of a tour on every change. |
| `TourMenuVersioning` | `false` | Keep versions for saves that changed only the menu too: none for the shopping list, one per ten-minute sitting of planning. |
| `TourVersionEditable` | `false` | Allow editing an old version. |

## Building from source

### Rust

Needs a Rust toolchain and [trunk](https://trunkrs.dev/); both are installed by
`rust/setup.sh`, which is also what VS Code offers to run when the folder is opened.

```
./rust/build-and-run.sh          # build the client and the server, run both
cd rust && cargo test --workspace
```

The script prints share links that log in and open a tour. Everything is explained at
length in [`rust/GUIDE.md`](rust/GUIDE.md).

```
docker build -f tourcalc.rust.docker -t tourcalc .
```

### What is where

| | |
|---|---|
| `rust/crates/tc-core` | The domain and the arithmetic — who owes whom, and the smallest set of payments that settles it. Checked against what the original C# implementation answered on the same tours (`rust/fixtures`). |
| `rust/crates/tc-server` | The API, the no-JavaScript text pages and storage. |
| `rust/crates/tc-web` | The browser client (Leptos, WebAssembly): Full and Mini. |

## Images

| Tag | Built from | |
|---|---|---|
| `ghcr.io/dimmik/tourcalc:latest` | branch `prod` | **What a deployment follows.** |
| `ghcr.io/dimmik/tourcalc:prod-YYYYMMDD-HHmmssZ` | branch `prod` | The same image, dated — what to roll back to. The date is UTC, which is what the `Z` says, and the app shows it on the reader's own clock. Tags from before 2026-09-21 have no `Z` and are +03:00. |
| `ghcr.io/dimmik/tourcalc:beta-latest` | branches `beta/**` | Where the temporary things live, with dated tags beside it as above. |
| `ghcr.io/dimmik/tourcalc:blazor-latest` | — | The last C# build, no longer built: the code left `prod` on 2026-12-08 and is kept in the tag `backup/2026-12-08-dotnet`. |
| `ghcr.io/dimmik/tourcalc:experiments-rust` | branches `experiments/**` | A working branch. |

The two moving tags say nothing about what the app is written in, on purpose: `latest` is
whatever `prod` builds today. Which implementation that is shows on the build page and in
the `X-Tourcalc-Version` header of every response, so the answer is one request away — but
no server has to be edited the day it changes.

## History

Tourcalc was a C# app (ASP.NET Core and Blazor WebAssembly, with a Telegram bot and the
Classic interface). The Rust port replaced it in `prod` in 2026: the same API, the same
database and the same screens, checked against it. The C# code, the bot included, was
removed from `prod` on 2026-12-08 and is kept in the git tag `backup/2026-12-08-dotnet`.

How it is built and how to work on it: [`rust/GUIDE.md`](rust/GUIDE.md).
