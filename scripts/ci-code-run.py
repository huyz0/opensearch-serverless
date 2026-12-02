#!/usr/bin/env python3
"""Fail-closed gate for a `ci` run that checks only the PR text.

  ci-code-run.py REPO HEAD_SHA SELF_RUN_ID   wait for, then require, a green code run
  ci-code-run.py --self-test                 prove the decision on fixed examples

A description or label edit runs `ci` in text-only mode (about 20 s, no build).
That run reports a check named `ci` on the same commit as the code run, so a
green text run beside a cancelled or failed code run would read as a pass. This
script makes the text run pass only if another `ci` run on the head commit
finished its last step ("code checked", which runs only when every step before
it passed): it waits while such a run is still going, and fails if none passed.

GitHub's runs listing filtered by commit lags: a run started a minute ago can
be missing from it while the plain listing shows it. So the runs are read from
both, and a commit with no run found yet is given a few minutes before it fails.
"""
import json
import subprocess
import sys
import time

MARKER = "code checked"
# A code run is cut off at 25 minutes (the job's timeout-minutes), and a push
# with its description edit starts both runs together: wait almost that long,
# within this job's own 25, so a code run that takes 21 minutes is not missed.
WAIT_SECONDS = 24 * 60
POLL_SECONDS = 30
# How long a commit with no code run found is waited for: the filtered listing
# was seen without a run for over a minute after it started.
GRACE_SECONDS = 5 * 60


def decide(runs, young=False):
    """runs: [{status, checked}] for every other `ci` run on the commit; young:
    whether the grace for a run not yet listed has not run out.
    Returns "pass", "wait" or "fail"."""
    if any(r["checked"] for r in runs):
        return "pass"
    if any(r["status"] != "completed" for r in runs):
        return "wait"
    if not runs and young:
        return "wait"
    return "fail"


def runs_on(listings, sha, self_id):
    """The pull-request runs on `sha` other than this one, each once, from
    several listings of runs."""
    seen = {}
    for listing in listings:
        for run in listing:
            if run["id"] != self_id and run["head_sha"] == sha and run["event"] == "pull_request":
                seen[run["id"]] = run
    return list(seen.values())


def gh(path):
    out = subprocess.run(["gh", "api", path], capture_output=True, text=True, check=True).stdout
    return json.loads(out)


def other_runs(repo, sha, self_id):
    base = f"repos/{repo}/actions/workflows/ci.yml/runs"
    filtered = gh(f"{base}?head_sha={sha}&event=pull_request&per_page=50")["workflow_runs"]
    recent = gh(f"{base}?per_page=100")["workflow_runs"]
    runs = []
    for run in runs_on([filtered, recent], sha, self_id):
        checked = False
        if run["status"] == "completed":
            jobs = gh(f"repos/{repo}/actions/runs/{run['id']}/jobs")["jobs"]
            checked = any(s["name"] == MARKER and s["conclusion"] == "success"
                          for j in jobs for s in j["steps"])
        runs.append({"status": run["status"], "checked": checked})
    return runs


def self_test():
    done_ok, done_bad, going = {"status": "completed", "checked": True}, {"status": "completed", "checked": False}, {"status": "in_progress", "checked": False}
    cases = [
        ([], "fail"),
        ([done_bad], "fail"),
        ([done_bad, done_bad], "fail"),
        ([going], "wait"),
        ([done_bad, going], "wait"),
        ([done_ok], "pass"),
        ([done_bad, done_ok], "pass"),
        ([going, done_ok], "pass"),
    ]
    bad = [f"{runs} -> {got}, expected {want}" for runs, want in cases if (got := decide(runs)) != want]
    # No run listed yet: waited for during the grace, a failure after it.
    for young, want in [(True, "wait"), (False, "fail")]:
        if (got := decide([], young)) != want:
            bad.append(f"[] young={young} -> {got}, expected {want}")
    if decide([done_bad], True) != "fail":
        bad.append("a failed run listed is a failure even during the grace")
    # A run only the unfiltered listing shows counts; this run and other commits do not.
    run = lambda i, sha="a", event="pull_request": {"id": i, "head_sha": sha, "event": event}
    merged = runs_on([[run(1)], [run(1), run(2), run(3, "b"), run(4, event="push"), run(9)]], "a", 9)
    if sorted(r["id"] for r in merged) != [1, 2]:
        bad.append(f"runs_on -> {[r['id'] for r in merged]}, expected [1, 2]")
    print("\n".join(bad) if bad else f"ci-code-run: self-test ok ({len(cases) + 4} cases)")
    return 1 if bad else 0


def main():
    if "--self-test" in sys.argv:
        return self_test()
    repo, sha, self_id = sys.argv[1], sys.argv[2], int(sys.argv[3])
    started = time.monotonic()
    deadline = started + WAIT_SECONDS
    while True:
        young = time.monotonic() - started < GRACE_SECONDS
        verdict = decide(other_runs(repo, sha, self_id), young)
        if verdict == "pass":
            print(f"a code run on {sha[:12]} passed every step")
            return 0
        if verdict == "fail":
            print(f"::error::no `ci` run on {sha[:12]} finished its checks (cancelled, failed or never started): re-run the code run, this text run proves nothing")
            return 1
        if time.monotonic() > deadline:
            print(f"::error::the code run is still going after {WAIT_SECONDS // 60} minutes")
            return 1
        print("code run still going; waiting")
        time.sleep(POLL_SECONDS)


if __name__ == "__main__":
    sys.exit(main())
