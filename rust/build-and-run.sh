#!/usr/bin/env bash
#
# Builds the Rust server and the Rust client and runs the two together, so the whole app can
# be clicked through.
#
#   ./rust/build-and-run.sh              build everything and run
#   ./rust/build-and-run.sh --fast       skip rebuilding the client (reuse the last one)
#   ./rust/build-and-run.sh --port 5555  listen somewhere else
#
# (The --blazor mode, serving the C# client on the same links, went with the C# code on
# 08.12.2026; it is in the tag backup/2026-12-08-dotnet.)

set -euo pipefail

cd "$(dirname "$0")/.."   # repository root
ROOT="$PWD"

PORT=5401
PUBLISH=1
for arg in "$@"; do
    case "$arg" in
        --fast) PUBLISH=0 ;;
        --rust-ui) ;;             # the only client now; still accepted
        --port) ;;                       # value is read below
        --port=*) PORT="${arg#*=}" ;;
        ''|*[!0-9]*) ;;                  # not a number: ignore
        *) PORT="$arg" ;;                # bare number after --port
    esac
done

say() { printf '\033[1;34m==\033[0m %b\n' "$*"; }
die() { printf '\033[1;31m!!\033[0m %s\n' "$*" >&2; exit 1; }

# --- the tools ---------------------------------------------------------------------------
# cargo lives in the home directory when rustup put it there, which a non-login shell may
# not have on PATH yet.
CARGO=$(command -v cargo || true)
[ -z "$CARGO" ] && [ -x "$HOME/.cargo/bin/cargo" ] && CARGO="$HOME/.cargo/bin/cargo"
[ -z "$CARGO" ] && die "cargo not found. Install with: curl https://sh.rustup.rs -sSf | sh"

WWWROOT="$ROOT/rust/crates/tc-web/dist"

# --- the front end -------------------------------------------------------------------------
if [ "$PUBLISH" = 1 ]; then
    TRUNK=$(command -v trunk || true)
    [ -z "$TRUNK" ] && [ -x "$HOME/.cargo/bin/trunk" ] && TRUNK="$HOME/.cargo/bin/trunk"
    [ -z "$TRUNK" ] && die "trunk not found. Install with: cargo install trunk"
    say "building the Rust client…"
    ( cd "$ROOT/rust/crates/tc-web" && "$TRUNK" build --release ) \
        || die "building the Rust client failed"
fi

[ -d "$WWWROOT" ] || die "no front end at $WWWROOT - run once without --fast"

# --- the server --------------------------------------------------------------------------
say "building the server…"
"$CARGO" build --profile server --manifest-path "$ROOT/rust/Cargo.toml" -p tc-server --quiet

BIN="$ROOT/rust/target/server/tc-server"
[ -x "$BIN" ] || die "the server did not build"

if command -v ss >/dev/null && ss -ltn 2>/dev/null | grep -q ":$PORT "; then
    die "port $PORT is busy. Pass another one: $0 --port 5555"
fi

# --- what to open ------------------------------------------------------------------------
SEED="$ROOT/rust/fixtures/inmemory-tours.json"
LINKS=$(python3 - "$SEED" "$PORT" <<'PY' 2>/dev/null || true
import json, sys, collections
seed, port = sys.argv[1], sys.argv[2]
tours = json.load(open(seed, encoding="utf-8-sig"))
# The seed is written in two spellings; read both.
def get(t, name):
    for k, v in t.items():
        if k.lower() == name.lower():
            return v
    return None
rows = []
for t in tours:
    tid, code = get(t, "id") or get(t, "guid"), get(t, "accessCodeMD5")
    name, sp = get(t, "name") or "", get(t, "spendings") or []
    if tid and code:
        rows.append((len(sp), tid, code, name))
rows.sort(reverse=True)
seen = set()
for _, tid, code, name in rows:
    if tid in seen:
        continue
    seen.add(tid)
    print(f"http://localhost:{port}/goto/{code}/{tid}\t{name}")
PY
)

echo
say "listening on \033[1mhttp://localhost:$PORT/\033[0m"
echo
echo "  A share link logs you in and opens the tour - no access code to type:"
echo
if [ -n "$LINKS" ]; then
    printf '%b\n' "$LINKS" | head -4 | while IFS=$'\t' read -r url name; do
        printf '    \033[1;36m%s\033[0m\n      %s\n' "$url" "$name"
    done
else
    echo "    http://localhost:$PORT/  (could not read the seed file for share links)"
fi
echo
echo "  Or open http://localhost:$PORT/ and type an access code. 'admin:master' logs in as"
echo "  administrator and shows every tour."
echo
printf "  Serving the \033[1mRust\033[0m client: the tour list and all four tabs, with adding,\n"
echo "  editing and deleting, and the per-person breakdowns behind every figure."
echo "  The arithmetic runs in the browser, on the same tc-core the server uses, and"
echo "  edits made with no network wait in a queue until there is one."
echo
say "Ctrl+C to stop"
echo

MasterKey="${MasterKey:-master}" \
InMemoryFileName="$SEED" \
StaticFilesDir="$WWWROOT" \
Listen="0.0.0.0:$PORT" \
exec "$BIN"
