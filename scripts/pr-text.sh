#!/usr/bin/env bash
# Reads a pull request's current title and description into DIR (title.txt,
# body.md), removing the tool-appended Claude Code footer from the description
# on GitHub too, for scripts/check-pr.py. Run by the `ci` job on each push and
# by `pr-text.yml` on each description edit.
#
# Usage: scripts/pr-text.sh DIR
# Env: PR, GITHUB_REPOSITORY, GH_TOKEN; BODY, TITLE (the event's, used when the
#      current ones cannot be read).
set -euo pipefail
tmp="$1"
mkdir -p "$tmp"

# The event's body is the one at push time; read the current one, so a
# description fixed after the push is what this run checks.
gh pr view "$PR" --repo "$GITHUB_REPOSITORY" --json body --jq .body > "$tmp/body.md" 2>/dev/null \
  || printf '%s' "${BODY:-}" > "$tmp/body.md"
gh pr view "$PR" --repo "$GITHUB_REPOSITORY" --json title --jq .title > "$tmp/title.txt" 2>/dev/null \
  || printf '%s' "${TITLE:-}" > "$tmp/title.txt"
# The tool layer appends a Claude Code footer to every body a session writes,
# and again on each edit through it; the owner's rule is no AI attribution.
# Remove that footer with the job's token (an edit made with it starts no
# further run). If the edit fails, the unstripped body is checked, and
# check-pr.py refuses it.
cp "$tmp/body.md" "$tmp/body.orig.md"
if python3 scripts/strip-pr-footer.py "$tmp/body.md"; then
  gh pr edit "$PR" --repo "$GITHUB_REPOSITORY" --body-file "$tmp/body.md" \
    || { echo "::warning::could not remove the footer from the PR body"; cp "$tmp/body.orig.md" "$tmp/body.md"; }
fi
rm -f "$tmp/body.orig.md"
