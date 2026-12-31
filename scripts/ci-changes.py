#!/usr/bin/env python3
"""Decides what a change needs CI to run.

  ci-changes.py FILE                       changed paths, one per line
  ci-changes.py FILE --retest-after DELTA  only what FILE's change needs
                                           again after DELTA's paths changed
  ci-changes.py FILE --retest-each DIR     the same for each pull request of a
                                           batch: DIR holds <n>.paths and
                                           <n>.delta per pull request; the
                                           answer is the union
  ci-changes.py --self-test                prove the classification on fixed examples

Prints `key=value` lines (append them to $GITHUB_OUTPUT):
  full=true|false     run everything: Cargo.lock, the root manifest, the
                      toolchain, .cargo/, CI workflows or the gate changed
  rust=true|false     any Rust build or test is needed
  packages=<-p list>  the changed crates plus every workspace crate that
                      depends on them, as `-p a -p b` (empty when full)

Docs-only and script-only changes give rust=false: the tree checks still run.

--retest-after is for a merge-queue run whose pull request already passed a
code run on another `main`: DELTA lists what differs between the `main` that
run was merged with and the queue's parent. A crate needs testing again only
if both changes reach it (the intersection of the two affected sets): one
only the pull request reaches has the closure that pull request run tested,
and one only DELTA reaches has the closure the queue's parent was checked
with.
--retest-each is for a Mergify batch, several pull requests tested together:
each one's DELTA also holds the other pull requests' paths, so a crate two of
them reach is tested again, and the batch needs the union of the answers.
Any path this script does not recognise answers "run everything", because a
wrong skip costs more than a wasted run.

Cannot catch: a crate that reads a non-Rust file outside its directory and is
not listed in READS below (the crate's tests then miss that file's change).
"""
import json
import os
import re
import subprocess
import sys

from checklib import ROOT

FULL = [r"^Cargo\.lock$", r"^Cargo\.toml$", r"^rust-toolchain\.toml$", r"^\.cargo/",
        r"^\.config/nextest\.toml$", r"^\.github/workflows/", r"^scripts/gate\.sh$", r"^scripts/coverage\.sh$"]
TREE_ONLY = [r"\.md$", r"^\.mergify\.yml$", r"^docs/", r"^\.agents/", r"^\.claude/", r"^scripts/", r"^\.githooks/",
             r"^\.github/pull_request_template\.md$", r"^LICENSE$", r"^\.git(ignore|attributes)$", r"^CLAUDE\.md$"]
CRATE = re.compile(r"^crates/([^/]+)/")
# Files outside crates/ that a crate's tests read: a change to one is a change
# to that crate.
READS = [(r"^docs/compatibility\.md$", "oss-node"), (r"^docs/plugin/", "oss-ext-grpc")]


def workspace():
    """{crate dir name: package name} and {package: set of workspace deps}."""
    meta = json.loads(subprocess.run(
        ["cargo", "metadata", "--no-deps", "--format-version", "1"],
        cwd=ROOT, capture_output=True, text=True, check=True).stdout)
    names = {p["name"] for p in meta["packages"]}
    by_dir, deps = {}, {}
    for p in meta["packages"]:
        d = re.search(r"crates[/\\]([^/\\]+)[/\\]Cargo\.toml$", p["manifest_path"])
        if d:
            by_dir[d.group(1)] = p["name"]
        deps[p["name"]] = {x["name"] for x in p["dependencies"] if x["name"] in names}
    return by_dir, deps


def affected(paths, by_dir, deps):
    """(full, the changed crates and every workspace crate depending on them)."""
    full, crates = False, set()
    for path in paths:
        if read_by := [c for p, c in READS if re.search(p, path)]:
            crates.update(read_by)
        elif any(re.search(p, path) for p in FULL):
            full = True
        elif (m := CRATE.match(path)) and m.group(1) in by_dir:
            if not path.endswith(".md"):
                crates.add(by_dir[m.group(1)])
        elif any(re.search(p, path) for p in TREE_ONLY):
            continue
        else:
            full = True
    affected = set(crates)
    grew = True
    while grew:
        grew = False
        for pkg, ds in deps.items():
            if pkg not in affected and ds & affected:
                affected.add(pkg)
                grew = True
    return full, affected


def outputs(full, crates):
    rust = full or bool(crates)
    packages = "" if full else " ".join(f"-p {p}" for p in sorted(crates))
    return {"full": str(full).lower(), "rust": str(rust).lower(), "packages": packages}


def classify(paths, by_dir, deps):
    return outputs(*affected(paths, by_dir, deps))


def retest(paths, delta, by_dir, deps):
    """What `paths` needs again once `delta` changed under it: a full side
    stands for every crate, so the other side's set is the answer."""
    (full_a, a), (full_b, b) = affected(paths, by_dir, deps), affected(delta, by_dir, deps)
    if full_a and full_b:
        return outputs(True, set())
    if full_a:
        return outputs(False, b)
    if full_b:
        return outputs(False, a)
    return outputs(False, a & b)


def retest_each(pairs, by_dir, deps):
    """The union of retest() over (paths, delta) pairs, one per pull request."""
    full, crates = False, set()
    for paths, delta in pairs:
        got = retest(paths, delta, by_dir, deps)
        if got["full"] == "true":
            full = True
        crates.update(p for p in got["packages"].split() if p != "-p")
    return outputs(full, set() if full else crates)


def read_pairs(folder):
    """(paths, delta) per `<n>.paths` file in `folder` and its `<n>.delta`."""
    names = sorted(f[:-len(".paths")] for f in os.listdir(folder) if f.endswith(".paths"))
    return [(read_paths(os.path.join(folder, n + ".paths")), read_paths(os.path.join(folder, n + ".delta")))
            for n in names]


def self_test():
    by_dir = {"types": "oss-types", "blob": "oss-blob", "reader": "oss-reader", "node": "oss-node"}
    deps = {"oss-types": set(), "oss-blob": {"oss-types"}, "oss-reader": {"oss-blob"}, "oss-node": {"oss-reader"}}
    cases = [
        (["docs/ci.md", "README.md"], {"full": "false", "rust": "false", "packages": ""}),
        (["scripts/check-links.py"], {"full": "false", "rust": "false", "packages": ""}),
        (["crates/blob/README.md"], {"full": "false", "rust": "false", "packages": ""}),
        (["docs/compatibility.md"], {"full": "false", "rust": "true", "packages": "-p oss-node"}),
        (["crates/reader/src/lib.rs"], {"full": "false", "rust": "true", "packages": "-p oss-node -p oss-reader"}),
        (["crates/types/src/lib.rs"], {"full": "false", "rust": "true",
                                       "packages": "-p oss-blob -p oss-node -p oss-reader -p oss-types"}),
        (["Cargo.lock"], {"full": "true", "rust": "true", "packages": ""}),
        (["something/new.bin"], {"full": "true", "rust": "true", "packages": ""}),
    ]
    bad = [f"{paths} -> {got}, expected {want}" for paths, want in cases
           if (got := classify(paths, by_dir, deps)) != want]
    none = {"full": "false", "rust": "false", "packages": ""}
    retests = [
        # Nothing moved under the pull request: nothing to test again.
        (["crates/reader/src/lib.rs"], [], none),
        # Both reach oss-node through different crates: only the shared dependents.
        (["crates/reader/src/lib.rs"], ["crates/blob/src/lib.rs"],
         {"full": "false", "rust": "true", "packages": "-p oss-node -p oss-reader"}),
        # A docs-only delta reaches no crate.
        (["crates/types/src/lib.rs"], ["docs/ci.md"], none),
        # A full side stands for every crate: the other side decides.
        (["Cargo.lock"], ["crates/reader/src/lib.rs"],
         {"full": "false", "rust": "true", "packages": "-p oss-node -p oss-reader"}),
        (["crates/reader/src/lib.rs"], [".github/workflows/ci.yml"],
         {"full": "false", "rust": "true", "packages": "-p oss-node -p oss-reader"}),
        (["Cargo.lock"], ["Cargo.lock"], {"full": "true", "rust": "true", "packages": ""}),
    ]
    bad += [f"{paths} after {delta} -> {got}, expected {want}" for paths, delta, want in retests
            if (got := retest(paths, delta, by_dir, deps)) != want]
    reader, blob, types = "crates/reader/src/lib.rs", "crates/blob/src/lib.rs", "crates/types/src/lib.rs"
    batches = [
        # Two pull requests whose crates never meet, on an unchanged main.
        ([([reader], [blob]), ([blob], [reader])],
         {"full": "false", "rust": "true", "packages": "-p oss-node -p oss-reader"}),
        # One pull request alone, nothing moved: nothing to test again.
        ([([reader], [])], none),
        # Only docs in the others: nothing either.
        ([([reader], ["docs/ci.md"]), (["docs/ci.md"], [reader])], none),
        # A full answer for any one is the batch's answer.
        ([(["Cargo.lock"], ["Cargo.lock"]), ([reader], [blob])], {"full": "true", "rust": "true", "packages": ""}),
        # The union of what each needs again.
        ([([types], [blob]), ([reader], ["docs/ci.md"])],
         {"full": "false", "rust": "true", "packages": "-p oss-blob -p oss-node -p oss-reader"}),
    ]
    bad += [f"batch {pairs} -> {got}, expected {want}" for pairs, want in batches
            if (got := retest_each(pairs, by_dir, deps)) != want]
    total = len(cases) + len(retests) + len(batches)
    print("\n".join(bad) if bad else f"ci-changes: self-test ok ({total} cases)")
    return 1 if bad else 0


def read_paths(name):
    with open(name, encoding="utf-8") as f:
        return [line.strip() for line in f if line.strip()]


def main():
    if "--self-test" in sys.argv:
        return self_test()
    paths = read_paths(sys.argv[1])
    by_dir, deps = workspace()
    if "--retest-after" in sys.argv:
        delta = read_paths(sys.argv[sys.argv.index("--retest-after") + 1])
        result = retest(paths, delta, by_dir, deps)
    elif "--retest-each" in sys.argv:
        result = retest_each(read_pairs(sys.argv[sys.argv.index("--retest-each") + 1]), by_dir, deps)
    else:
        result = classify(paths, by_dir, deps)
    for k, v in result.items():
        print(f"{k}={v}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
