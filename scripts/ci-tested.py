#!/usr/bin/env python3
"""Finds the `ci` runs that already checked what a run is about to check.

  ci-tested.py merged REPO SHA [TREE]   verified=true when a queue run passed
                                        on SHA (GitHub's queue) or recorded
                                        TREE, SHA's tree (Mergify)
  ci-tested.py parent REPO QUEUE_REF    tested_parent=<sha>: the `main` the
                                        queued pull request's passed code run
                                        was merged with (empty when none)
  ci-tested.py batch REPO DIR           for a Mergify draft checked out as its
                                        merge with `main`: writes <n>.paths
                                        and <n>.delta per pull request into
                                        DIR for ci-changes.py --retest-each,
                                        and prints batch=<n> and trees=<list>
                                        (batch=0 when any part is unknown)
  ci-tested.py refreshed REPO           refreshed=<sha>: the `main` commit the
                                        last passed scheduled run built the
                                        caches on (empty when none)
  ci-tested.py --self-test              prove the decisions on fixed examples

The merge queue checks the very tree that then lands on `main`, so the `main`
run on that commit repeats it: `merged` lets that run only build, for the
caches. GitHub's queue pushes the commit it checked, so the commit is found by
its sha. Mergify squashes each pull request of a passed batch anew, so the
commit is new but its tree is one the batch draft holds: the queue run records
its draft's trees in a notice (TREES_TITLE), and `merged` looks for the tree.

A queue run repeats each pull request's run except where `main` moved since,
or where another pull request of the same batch reaches: `parent` (GitHub's
queue) and `batch` (Mergify) give what moved, and ci-changes.py narrows the
queue run to the crates both reach.

A pull request run records its merge parents in a notice annotation from its
last step (TITLE below); only a run that reached that step passed every
check. Any API error answers "nothing found", which runs every check: a
wrong skip costs more than a wasted run.
"""
import json
import os
import re
import subprocess
import sys

MARKER = "code checked"
TITLE = "tested on"
TREES_TITLE = "queue trees"
QUEUE_REF = re.compile(r"(?:^|/)gh-readonly-queue/[^/]+/pr-(\d+)-[0-9a-f]+$")
MERGIFY_BRANCH = "mergify/merge-queue/"
NOTICE = re.compile(r"parent=([0-9a-f]{40}) head=([0-9a-f]{40})")
SHA = re.compile(r"^[0-9a-f]{40}$")


def gh(path):
    out = subprocess.run(["gh", "api", path], capture_output=True, text=True, check=True, timeout=60).stdout
    return json.loads(out)


def git(*args):
    return subprocess.run(["git", *args], capture_output=True, text=True, check=True, timeout=60).stdout


def changed(a, b):
    """The paths that differ between two commits; a moved file counts at both
    its old and its new place, so the crate it left is tested too."""
    return {p for p in git("diff", "--name-only", "--no-renames", "-z", a, b).split("\0") if p}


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


def recorded_trees(annotations):
    """The trees a Mergify queue run recorded as checked."""
    trees = set()
    for a in annotations:
        if a.get("title") == TREES_TITLE:
            trees.update(t for t in (a.get("message") or "").split() if SHA.match(t))
    return trees


def pr_number(ref):
    m = QUEUE_REF.search(ref)
    return int(m.group(1)) if m else None


def mergify_runs(runs_page, repo):
    """The runs of Mergify's batch drafts, from branches of this repository."""
    return [r for r in runs_page
            if (r.get("head_branch") or "").startswith(MERGIFY_BRANCH)
            and (r.get("head_repository") or {}).get("full_name") == repo]


def runs(repo, query):
    return gh(f"repos/{repo}/actions/workflows/ci.yml/runs?{query}&per_page=30")["workflow_runs"]


def annotations_of_checked(repo, run_id):
    for job in checked_jobs(gh(f"repos/{repo}/actions/runs/{run_id}/jobs")["jobs"]):
        yield gh(f"repos/{repo}/check-runs/{job}/annotations?per_page=100")


def merged(repo, sha, tree=None):
    for run in runs(repo, f"head_sha={sha}&event=merge_group&status=success"):
        if run["head_sha"] == sha and checked_jobs(gh(f"repos/{repo}/actions/runs/{run['id']}/jobs")["jobs"]):
            return True
    if not tree:
        return False
    # No status filter: the batch merges once its queue-ok job passes, which
    # can be before the whole run reads as finished. The ci job's last step
    # decides, as everywhere here.
    # The newest ten batch runs that reached their last step; a batch that
    # just landed is among them.
    page = gh(f"repos/{repo}/actions/workflows/ci.yml/runs?event=pull_request&per_page=100")["workflow_runs"]
    seen = 0
    for run in mergify_runs(page, repo):
        found = False
        for notes in annotations_of_checked(repo, run["id"]):
            found = True
            if tree in recorded_trees(notes):
                return True
        seen += found
        if seen >= 10:
            break
    return False


def refreshed(page):
    """The head of the newest passed scheduled run in a runs page, or None."""
    done = [r for r in page if r.get("event") == "schedule" and r.get("conclusion") == "success"]
    return max(done, key=lambda r: r["created_at"])["head_sha"] if done else None


def head_parent(repo, head):
    """The `main` the newest passed code run of pull request head `head` was merged with."""
    # Newest first: the latest run was merged with the latest `main`.
    for run in sorted(runs(repo, f"head_sha={head}&event=pull_request&status=success"),
                      key=lambda r: r["created_at"], reverse=True):
        for notes in annotations_of_checked(repo, run["id"]):
            if found := tested_parent(notes, head):
                return found
    return None


def parent(repo, ref):
    number = pr_number(ref)
    if number is None:
        return None
    return head_parent(repo, gh(f"repos/{repo}/pulls/{number}")["head"]["sha"])


def chain(lines, base):
    """[(merge, pull request head)] of a Mergify draft, oldest first, from
    `git rev-list --first-parent --parents DRAFT` lines; None unless every
    commit down to `base` merges one pull request onto the one before it."""
    merges = []
    for line in lines:
        shas = line.split()
        if shas[0] == base:
            return list(reversed(merges))
        if len(shas) != 3:
            return None
        merges.append((shas[0], shas[2]))
    return None


def batch(repo, folder):
    """Writes the per-pull-request pairs and returns (count, the draft's
    trees); count is 0 when a pull request's passed run is not found, and
    the trees are empty too when the draft is not a chain of merges on base."""
    base, draft = git("rev-parse", "HEAD^1").strip(), git("rev-parse", "HEAD^2").strip()
    merges = chain(git("rev-list", "--first-parent", "--parents", "--max-count=200", draft).splitlines(), base)
    if not merges:
        return 0, []
    trees = [git("rev-parse", f"{m}^{{tree}}").strip() for m, _ in merges]
    diffs = [changed(f"{m}^1", m) for m, _ in merges]
    os.makedirs(folder, exist_ok=True)
    for k, (merge, head) in enumerate(merges):
        tested = head_parent(repo, head)
        if not tested or subprocess.run(["git", "merge-base", "--is-ancestor", tested, base]).returncode != 0:
            print(f"pull request head {head[:12]}: no passed run on an ancestor of main {base[:12]}")
            return 0, trees
        delta = changed(tested, base)
        for j, other in enumerate(diffs):
            if j != k:
                delta |= other
        print(f"pull request head {head[:12]} passed on {tested[:12]}; {len(delta)} paths changed under it")
        with open(os.path.join(folder, f"{k:03}.paths"), "w", encoding="utf-8") as f:
            f.write("".join(p + "\n" for p in sorted(diffs[k])))
        with open(os.path.join(folder, f"{k:03}.delta"), "w", encoding="utf-8") as f:
            f.write("".join(p + "\n" for p in sorted(delta)))
    return len(merges), trees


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
    trees = [([note(f"{p} {h}", TREES_TITLE)], {p, h}),
             # Only the trees notice counts, and only full shas in it.
             ([note(f"{p} {h}"), note(f"{other} short", TREES_TITLE)], {other}),
             ([{"title": TREES_TITLE, "message": None}], set())]
    bad += [f"recorded_trees({notes}) -> {got}, expected {want}" for notes, want in trees
            if (got := recorded_trees(notes)) != want]
    repo = "zeroio/opensearch-serverless"
    run = lambda branch, owner=repo: {"head_branch": branch, "head_repository": {"full_name": owner}}
    page = [run("mergify/merge-queue/cheeky-aligot-f5eeeb"), run("huy/x"),
            # A fork may name its branch like a draft; it is no draft.
            run("mergify/merge-queue/forged", "someone/fork"), run(None)]
    if (got := mergify_runs(page, repo)) != [page[0]]:
        bad.append(f"mergify_runs -> {got}, expected only the draft of this repository")
    m1, m2, h1, h2, base = "1" * 40, "2" * 40, "3" * 40, "4" * 40, "5" * 40
    chains = [
        # Newest first, as rev-list prints them: two pull requests on base.
        ([f"{m2} {m1} {h2}", f"{m1} {base} {h1}", f"{base} {other}"], [(m1, h1), (m2, h2)]),
        # A plain commit in the chain is not a merge of one pull request.
        ([f"{m2} {m1}", f"{m1} {base} {h1}", f"{base} {other}"], None),
        # A chain that never reaches base was built on another main.
        ([f"{m1} {other} {h1}", f"{other} {p}"], None),
        # The draft is base itself: nothing in it.
        ([f"{base} {other}"], []),
    ]
    bad += [f"chain({lines}) -> {got}, expected {want}" for lines, want in chains
            if (got := chain(lines, base)) != want]
    sched = lambda sha, at, conclusion="success", event="schedule": {
        "head_sha": sha, "created_at": at, "conclusion": conclusion, "event": event}
    refreshes = [
        ([sched(p, "2026-12-31T02:41:00Z"), sched(h, "2026-12-31T04:41:00Z")], h),
        # A failed refresh did not fill the caches; a push run is no refresh.
        ([sched(p, "2026-12-31T02:41:00Z"), sched(h, "2026-12-31T04:41:00Z", "failure"),
          sched(other, "2026-12-31T05:00:00Z", event="push")], p),
        ([], None),
    ]
    bad += [f"refreshed({page}) -> {got}, expected {want}" for page, want in refreshes
            if (got := refreshed(page)) != want]
    refs = [("gh-readonly-queue/main/pr-2403-48def115b", 2403),
            ("refs/heads/gh-readonly-queue/main/pr-7-0123abc", 7),
            ("refs/heads/main", None),
            ("gh-readonly-queue/main/pr-x-0123", None)]
    bad += [f"pr_number({ref}) -> {got}, expected {want}" for ref, want in refs if (got := pr_number(ref)) != want]
    total = 2 + len(cases) + len(trees) + len(chains) + len(refreshes) + len(refs)
    print("\n".join(bad) if bad else f"ci-tested: self-test ok ({total} cases)")
    return 1 if bad else 0


def main():
    if "--self-test" in sys.argv:
        return self_test()
    mode, repo = sys.argv[1], sys.argv[2]
    what = sys.argv[3] if len(sys.argv) > 3 else ""
    try:
        if mode == "merged":
            tree = sys.argv[4] if len(sys.argv) > 4 else None
            print(f"verified={str(merged(repo, what, tree)).lower()}")
        elif mode == "parent":
            print(f"tested_parent={parent(repo, what) or ''}")
        elif mode == "refreshed":
            page = gh(f"repos/{repo}/actions/workflows/ci.yml/runs?event=schedule&branch=main&per_page=10")
            print(f"refreshed={refreshed(page['workflow_runs']) or ''}")
        elif mode == "batch":
            count, trees = batch(repo, what)
            print(f"batch={count}")
            print(f"trees={' '.join(trees)}")
        else:
            print(f"unknown mode {mode}", file=sys.stderr)
            return 2
    # Anything unexpected (gh missing, a timeout, an odd payload) runs every
    # check rather than failing the job.
    except Exception as e:  # noqa: BLE001
        print(f"::warning::could not read earlier runs ({e}); running every check", file=sys.stderr)
        print({"merged": "verified=false", "parent": "tested_parent=", "refreshed": "refreshed="}.get(mode, "batch=0\ntrees="))
    return 0


if __name__ == "__main__":
    sys.exit(main())
