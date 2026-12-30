#!/usr/bin/env bash
# Turns on the merge queue for main (docs/ci.md, "Merge queue"): a ruleset that
# requires the `ci` check and queues squash merges, plus the repository
# settings the queue needs (auto-merge on, squash commit = PR title and body).
#
# Usage: scripts/merge-queue-setup.sh [--dry-run] [--bypass-admins] [--remove]
#   --dry-run        print the requests, change nothing
#   --bypass-admins  repository admins may still merge around the queue
#   --remove         delete the ruleset again (settings are left as they are)
# Env: REPO (default zeroio/opensearch-serverless), GROUP (default 8),
#      WAIT_MINUTES (default 10), TIMEOUT_MINUTES (default 120).
set -euo pipefail
# Print gh output inline instead of opening it in a pager.
export GH_PAGER=cat PAGER=cat

REPO="${REPO:-zeroio/opensearch-serverless}"
GROUP="${GROUP:-8}"
WAIT_MINUTES="${WAIT_MINUTES:-10}"
TIMEOUT_MINUTES="${TIMEOUT_MINUTES:-120}"
NAME="main: ci + merge queue"
DRY=0 BYPASS=0 REMOVE=0
for a in "$@"; do
  case "$a" in
    --dry-run) DRY=1 ;;
    --bypass-admins) BYPASS=1 ;;
    --remove) REMOVE=1 ;;
    *) echo "unknown argument: $a" >&2; exit 2 ;;
  esac
done

run() { if [ "$DRY" = 1 ]; then echo "+ $*"; else "$@"; fi; }

existing=$(gh api "repos/$REPO/rulesets" --jq ".[] | select(.name == \"$NAME\") | .id")

if [ "$REMOVE" = 1 ]; then
  [ -n "$existing" ] || { echo "no ruleset named '$NAME'"; exit 0; }
  run gh api -X DELETE "repos/$REPO/rulesets/$existing"
  echo "removed ruleset $existing"
  exit 0
fi

# Without a merge_group trigger the queue waits for a check that never starts.
# Read the raw file into a variable: no base64 (macOS and GNU differ) and no
# early-exiting grep in a pipe (SIGPIPE under pipefail).
ci_yml=$(gh api -H "Accept: application/vnd.github.raw" "repos/$REPO/contents/.github/workflows/ci.yml")
case "$ci_yml" in
  *$'\n  merge_group:'*) ;;
  *) echo "ci.yml on the default branch has no merge_group trigger; merge that first" >&2; exit 1 ;;
esac

run gh api -X PATCH "repos/$REPO" \
  -F allow_auto_merge=true \
  -f squash_merge_commit_title=PR_TITLE \
  -f squash_merge_commit_message=PR_BODY

bypass='[]'
# Actor 5 is the built-in admin role.
[ "$BYPASS" = 1 ] && bypass='[{"actor_id":5,"actor_type":"RepositoryRole","bypass_mode":"always"}]'

body=$(mktemp)
trap 'rm -f "$body"' EXIT
cat > "$body" <<JSON
{
  "name": "$NAME",
  "target": "branch",
  "enforcement": "active",
  "conditions": {"ref_name": {"include": ["~DEFAULT_BRANCH"], "exclude": []}},
  "bypass_actors": $bypass,
  "rules": [
    {"type": "required_status_checks", "parameters": {
      "strict_required_status_checks_policy": false,
      "do_not_enforce_on_create": false,
      "required_status_checks": [{"context": "ci", "integration_id": 15368}]}},
    {"type": "merge_queue", "parameters": {
      "merge_method": "SQUASH",
      "grouping_strategy": "ALLGREEN",
      "max_entries_to_build": $GROUP,
      "min_entries_to_merge": 1,
      "max_entries_to_merge": $GROUP,
      "min_entries_to_merge_wait_minutes": $WAIT_MINUTES,
      "check_response_timeout_minutes": $TIMEOUT_MINUTES}}
  ]
}
JSON

if [ -n "$existing" ]; then
  [ "$DRY" = 1 ] && cat "$body"
  run gh api -X PUT "repos/$REPO/rulesets/$existing" --input "$body" --jq '.id, ._links.html.href'
else
  [ "$DRY" = 1 ] && cat "$body"
  run gh api -X POST "repos/$REPO/rulesets" --input "$body" --jq '.id, ._links.html.href'
fi
