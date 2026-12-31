#!/usr/bin/env bash
# Sets up the merge queue for main (docs/ci.md, "Merge queue"): a ruleset on
# the default branch that requires the `ci` check.
#
# Mergify (the default): the ruleset requires `ci` and lets the Mergify app
# merge (exempt bypass); the queue itself is .mergify.yml, so that file must be
# on the default branch first, and the app must have access to the repository.
# GitHub (--github): the ruleset also holds GitHub's own merge_queue rule and
# the repository settings it needs (auto-merge on, squash commit = PR title
# and body); this is the setup before the switch, kept to switch back.
#
# Usage: scripts/merge-queue-setup.sh [--github] [--dry-run] [--bypass-admins] [--remove]
#   --github         GitHub's merge queue instead of Mergify's
#   --dry-run        print the requests, change nothing
#   --bypass-admins  repository admins may still merge around the queue
#   --remove         delete the ruleset again (settings are left as they are)
# Env: REPO (default zeroio/opensearch-serverless); GitHub's queue only:
#      GROUP (default 8), WAIT_MINUTES (default 10), TIMEOUT_MINUTES (default 120);
#      Mergify only: MERGIFY_APP_ID (default: looked up, else 10562).
set -euo pipefail
# Print gh output inline instead of opening it in a pager.
export GH_PAGER=cat PAGER=cat

REPO="${REPO:-zeroio/opensearch-serverless}"
GROUP="${GROUP:-8}"
WAIT_MINUTES="${WAIT_MINUTES:-10}"
TIMEOUT_MINUTES="${TIMEOUT_MINUTES:-120}"
NAME="main: ci + merge queue"
DRY=0 BYPASS=0 REMOVE=0 GITHUB=0
for a in "$@"; do
  case "$a" in
    --github) GITHUB=1 ;;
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

# Read raw files into a variable: no base64 (macOS and GNU differ) and no
# early-exiting grep in a pipe (SIGPIPE under pipefail).
ci_yml=$(gh api -H "Accept: application/vnd.github.raw" "repos/$REPO/contents/.github/workflows/ci.yml")
if [ "$GITHUB" = 1 ]; then
  # Without a merge_group trigger the queue waits for a check that never starts.
  case "$ci_yml" in
    *$'\n  merge_group:'*) ;;
    *) echo "ci.yml on the default branch has no merge_group trigger; merge that first" >&2; exit 1 ;;
  esac
  run gh api -X PATCH "repos/$REPO" \
    -F allow_auto_merge=true \
    -f squash_merge_commit_title=PR_TITLE \
    -f squash_merge_commit_message=PR_BODY
else
  # Without .mergify.yml and the queue-ok job, Mergify has no queue to run.
  gh api "repos/$REPO/contents/.mergify.yml" --jq .path > /dev/null 2>&1 \
    || { echo ".mergify.yml is not on the default branch; merge that first" >&2; exit 1; }
  case "$ci_yml" in
    *$'\n  queue-ok:'*) ;;
    *) echo "ci.yml on the default branch has no queue-ok job; merge that first" >&2; exit 1 ;;
  esac
  app_id="${MERGIFY_APP_ID:-$(gh api apps/mergify --jq .id 2>/dev/null || echo 10562)}"
  echo "Mergify app id: $app_id"
fi

# Actor 5 is the built-in admin role; Mergify merges as its app, exempt from
# the ruleset (its own merge_conditions are the gate).
bypass='[]'
if [ "$GITHUB" = 1 ]; then
  [ "$BYPASS" = 1 ] && bypass='[{"actor_id":5,"actor_type":"RepositoryRole","bypass_mode":"always"}]'
else
  bypass="[{\"actor_id\":$app_id,\"actor_type\":\"Integration\",\"bypass_mode\":\"exempt\"}"
  [ "$BYPASS" = 1 ] && bypass="$bypass,{\"actor_id\":5,\"actor_type\":\"RepositoryRole\",\"bypass_mode\":\"always\"}"
  bypass="$bypass]"
fi

queue_rule=""
[ "$GITHUB" = 1 ] && queue_rule=$(cat <<JSON
,
    {"type": "merge_queue", "parameters": {
      "merge_method": "SQUASH",
      "grouping_strategy": "ALLGREEN",
      "max_entries_to_build": $GROUP,
      "min_entries_to_merge": 1,
      "max_entries_to_merge": $GROUP,
      "min_entries_to_merge_wait_minutes": $WAIT_MINUTES,
      "check_response_timeout_minutes": $TIMEOUT_MINUTES}}
JSON
)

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
      "required_status_checks": [{"context": "ci", "integration_id": 15368}]}}$queue_rule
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
