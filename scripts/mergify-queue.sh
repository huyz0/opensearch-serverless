#!/usr/bin/env bash
# Queues pull requests in Mergify's merge queue (docs/ci.md, "Merge queue") by
# ticking "Queue this pull request" (or "Requeue" after a push dequeued it) in
# Mergify's newest control comment on each. A session cannot queue with an
# `@mergifyio queue` comment: the mention arrives rewritten and Mergify never
# sees it.
#
# Usage: scripts/mergify-queue.sh <pr-number>...
# Env: REPO (default zeroio/opensearch-serverless).
set -euo pipefail
export GH_PAGER=cat PAGER=cat

REPO="${REPO:-zeroio/opensearch-serverless}"
[ "$#" -gt 0 ] || { echo "usage: $0 <pr-number>..." >&2; exit 2; }
body=$(mktemp)
trap 'rm -f "$body"' EXIT

for n in "$@"; do
  c=$(gh api "repos/$REPO/issues/$n/comments?per_page=100" --jq '
      [.[] | select(.user.login == "mergify[bot]")
           | select(.body | test("- \\[ \\] [^\n]*<!-- mergify:queue-control:(re)?queue -->"))]
      | sort_by(.updated_at) | last | .id // empty')
  if [ -z "$c" ]; then
    echo "$n: no unticked Mergify queue box (already queued, or Mergify has not commented yet)"
    continue
  fi
  gh api "repos/$REPO/issues/comments/$c" --jq .body \
    | perl -0pe 's/- \[ \] ([^\n]*<!-- mergify:queue-control:(?:re)?queue -->)/- [x] $1/' > "$body"
  gh api -X PATCH "repos/$REPO/issues/comments/$c" -F body=@"$body" > /dev/null
  echo "$n: queue request recorded (comment $c)"
done
