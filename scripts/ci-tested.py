#!/usr/bin/env python3
"""Finds the `ci` runs that already checked what a run is about to check.

  ci-tested.py merged REPO SHA          verified=true when a merge-queue run on
                                        SHA passed every step
  ci-tested.py parent REPO QUEUE_REF    tested_parent=<sha>: the `main` the
                                        queued pull request's passed code run
                                        was merged with (empty when none)
  ci-tested.py --self-test              prove the decisions on fixed examples

The merge queue checks the very commit that then lands on `main` (the queue
pushes its temporary commit), so the `main` run on that commit repeats it:
`merged` lets that run only build, for the caches. A queue run repeats the
pull request's run except where `main` moved since: `parent` gives that run's
`main`, and ci-changes.py --retest-after narrows the queue run to the crates
both changes reach.

A pull request run records its merge parents in a notice annotation from its
last step (TITLE below); only a run that reached that step passed every
check. Any API error answers "nothing found", which runs every check: a
wrong skip costs more than a wasted run.
"""
import json
import re
import subprocess
import sys

MARKER = "code checked"
TITLE = "tested on"
QUEUE_REF = re.compile(r"(?:^|/)gh-readonly-queue/[^/]+/pr-(\d+)-[0-9a-f]+$")
NOTICE = re.compile(r"parent=([0-9a-f]{40}) head=([0-9a-f]{40})")


def gh(path):
    out = subprocess.run(["gh", "api", path], capture_output=True, text=True, check=True, timeout=60).stdout
    return json.loads(out)


def checked_jobs(jobs):
    """The ids of the jobs whose last step, MARKER, passed."""
    return [j["id"] for j in jobs
            if any(s["name"] == MARKER and s["conclusion"] == "success" for s in j["steps"])]


def tested_parent(annotations, head):
    """The merge parent a run recorded for `head`, or None."""
    for a in annotations:
        if a.get("title") == TITLE and (m := NOTICE.search(a.get("message") or "")) and m.group(2) == head:
            return m.group(1)
    return None


def pr_number(ref):
    m = QUEUE_REF.search(ref)
    return int(m.group(1)) if m else None


def runs(repo, query):
    return gh(f"repos/{repo}/actions/workflows/ci.yml/runs?{query}&status=success&per_page=30")["workflow_runs"]


def merged(repo, sha):
    for run in runs(repo, f"head_sha={sha}&event=merge_group"):
        if run["head_sha"] == sha and checked_jobs(gh(f"repos/{repo}/actions/runs/{run['id']}/jobs")["jobs"]):
            return True
    return False


def parent(repo, ref):
    number = pr_number(ref)
    if number is None:
        return None
    head = gh(f"repos/{repo}/pulls/{number}")["head"]["sha"]
    # Newest first: the latest run was merged with the latest `main`.
    for run in sorted(runs(repo, f"head_sha={head}&event=pull_request"), key=lambda r: r["created_at"], reverse=True):
        for job in checked_jobs(gh(f"repos/{repo}/actions/runs/{run['id']}/jobs")["jobs"]):
            if found := tested_parent(gh(f"repos/{repo}/check-runs/{job}/annotations?per_page=100"), head):
                return found
    return None


def self_test():
    bad = []
    step = lambda name, conclusion="success": {"name": name, "conclusion": conclusion}
    jobs = [{"id": 1, "steps": [step("tests"), step(MARKER)]},
            {"id": 2, "steps": [step("tests", "failure"), step(MARKER, "skipped")]},
            {"id": 3, "steps": [step("tests")]}]
    if checked_jobs(jobs) != [1]:
        bad.append(f"checked_jobs -> {checked_jobs(jobs)}, expected [1]")
    p, h, other = "a" * 40, "b" * 40, "c" * 40
    note = lambda msg, title=TITLE: {"title": title, "message": msg}
    cases = [
        ([note(f"parent={p} head={h}")], p),
        # A record for another head (the branch moved) is not this run's.
        ([note(f"parent={p} head={other}")], None),
        ([note("sccache 90%", "sccache stats"), note(f"parent={p} head={h}")], p),
        ([note(f"parent={p} head={h}", "something else")], None),
        ([note("parent=short head=short")], None),
        ([{"title": TITLE, "message": None}], None),
        ([], None),
    ]
    bad += [f"tested_parent({notes}) -> {got}, expected {want}" for notes, want in cases
            if (got := tested_parent(notes, h)) != want]
    refs = [("gh-readonly-queue/main/pr-2403-48def115b", 2403),
            ("refs/heads/gh-readonly-queue/main/pr-7-0123abc", 7),
            ("refs/heads/main", None),
            ("gh-readonly-queue/main/pr-x-0123", None)]
    bad += [f"pr_number({ref}) -> {got}, expected {want}" for ref, want in refs if (got := pr_number(ref)) != want]
    total = 1 + len(cases) + len(refs)
    print("\n".join(bad) if bad else f"ci-tested: self-test ok ({total} cases)")
    return 1 if bad else 0


def main():
    if "--self-test" in sys.argv:
        return self_test()
    mode, repo, what = sys.argv[1], sys.argv[2], sys.argv[3]
    try:
        if mode == "merged":
            print(f"verified={str(merged(repo, what)).lower()}")
        elif mode == "parent":
            print(f"tested_parent={parent(repo, what) or ''}")
        else:
            print(f"unknown mode {mode}", file=sys.stderr)
            return 2
    # Anything unexpected (gh missing, a timeout, an odd payload) runs every
    # check rather than failing the job.
    except Exception as e:  # noqa: BLE001
        print(f"::warning::could not read earlier runs ({e}); running every check", file=sys.stderr)
        print("verified=false" if mode == "merged" else "tested_parent=")
    return 0


if __name__ == "__main__":
    sys.exit(main())
