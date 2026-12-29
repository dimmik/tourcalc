#!/usr/bin/env bash
# Waits until no GitHub Actions run of one commit on a branch is still going, then prints them.
#
#   GH_TOKEN="$(cat <token file>)" tools/ci/wait.sh <branch> <sha prefix> [minutes, default 30]
#
# Prints e.g. "PROD · Rust image: success;PROD · Cloudflare Worker: success;" and exits 0 if
# all succeeded, 1 if one did not, 2 if time ran out or no run of that commit appeared,
# 3 if gh itself fails three times in a row (token, network).
# Runs start ~10-20 s after a push or merge; the Rust image takes ≈ 10-15 min.
# Run it in the background with the output in a log; a Monitor on the log reports it.
set -u
branch=$1 sha=$2 minutes=${3:-30}
repo=${TC_REPO:-dimmik/tourcalc}
end=$(( $(date +%s) + minutes * 60 ))
s="" fails=0
while [ "$(date +%s)" -lt "$end" ]; do
  if ! out=$(gh api "repos/$repo/actions/runs?branch=$branch&per_page=10" \
      --jq ".workflow_runs[]|select(.head_sha|startswith(\"$sha\"))|\"\(.name): \(.conclusion // .status)\"" 2>&1); then
    # a bad token or no network is not "no runs": give up after three tries in a row
    fails=$((fails + 1))
    if [ "$fails" -ge 3 ]; then echo "gh does not answer: $(echo "$out" | tail -1)"; exit 3; fi
    sleep 20; continue
  fi
  fails=0
  s=$(echo "$out" | grep -v '^$' | sort | tr '\n' ';')
  if [ -n "$s" ] && ! echo "$s" | grep -q "in_progress\|queued\|waiting\|requested\|pending"; then
    echo "$s"
    echo "$s" | tr ';' '\n' | grep -v '^$' | grep -qvE ': (success|skipped)$' && exit 1
    exit 0
  fi
  sleep 20
done
echo "timeout after $minutes min: ${s:-no runs of $sha on $branch}"
exit 2
