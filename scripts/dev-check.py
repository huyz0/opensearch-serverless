#!/usr/bin/env python3
"""Warm edit feedback, never qualification. See docs/ci.md#local-edit-loop.

Use --plan to inspect commands; default selection shares CI's classifier.
Explicit -p/--test/--filter narrow feedback only, never the final gate.
"""
import argparse
import os
import pathlib
import shlex
import subprocess
import sys
import time

from importlib.util import module_from_spec, spec_from_file_location

ROOT = pathlib.Path(__file__).resolve().parent.parent
spec = spec_from_file_location("ci_changes", ROOT / "scripts/ci-changes.py")
changes = module_from_spec(spec)
spec.loader.exec_module(changes)


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT)


def changed_paths(base):
    """Include committed, staged, unstaged, deleted and untracked inputs."""
    try:
        ancestor = git("merge-base", base, "HEAD").decode().strip()
        # Keep each layer: a worktree edit can cancel a staged/committed one.
        # A rename changes both crates; name-only rename detection omits the source.
        files = git("diff", "--no-renames", "--name-only", "-z", ancestor, "HEAD")
        files += git("diff", "--no-renames", "--cached", "--name-only", "-z")
        files += git("diff", "--no-renames", "--name-only", "-z")
        files += git("ls-files", "--others", "--exclude-standard", "-z")
        return sorted({os.fsdecode(p) for p in files.split(b"\0") if p})
    except subprocess.CalledProcessError:
        print(f"dev-check: cannot resolve {base}; using the whole workspace", flush=True)
        return None


def commands(args, paths, by_dir, deps):
    selected = changes.classify(paths, by_dir, deps) if paths else {"full": "true", "rust": "true"}
    packages = sorted(set(args.package))
    unknown = set(packages) - set(deps)
    if unknown:
        raise ValueError(f"unknown packages: {', '.join(sorted(unknown))}")
    if (args.test or args.filter) and not packages:
        raise ValueError("--test/--filter require an explicit -p package")
    if args.test and len(packages) != 1:
        raise ValueError("--test requires exactly one package")
    if args.quick and not packages:
        raise ValueError("--quick requires an explicit -p package; use the automatic loop for shared inputs")
    if args.filter and args.filter.startswith("-"):
        raise ValueError("--filter takes a Rust test-name substring, not a test-runner flag")
    steps = [] if args.quick else [["bash", "scripts/tree-checks.sh"], ["cargo", "fmt", "--all", "--check"]]
    if not packages and selected["rust"] == "false":
        return steps
    if packages:
        selection = [item for p in packages for item in ("-p", p)]
    else:
        selection = ["--workspace"] if selected["full"] == "true" else selected["packages"].split()
    common = ["--locked", "--all-features", *selection]
    target = ["--test", args.test] if args.test else []
    steps.append(["cargo", "clippy", *common, "--all-targets", "--", "-D", "warnings"])
    steps.append(["cargo", "nextest", "run", "--profile", "ci", "--no-tests", "fail",
                  *common, *target, *(["--", args.filter] if args.filter else [])])
    # nextest does not run doctests. A target/filter intentionally narrows feedback.
    if not (args.test or args.filter):
        steps.append(["cargo", "test", *common, "--doc"])
    return steps


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", default="origin/main")
    parser.add_argument("-p", "--package", action="append", default=[])
    parser.add_argument("--test", help="integration-test target in the explicit package")
    parser.add_argument("--filter", help="test-name substring; an empty selection fails")
    parser.add_argument("--quick", action="store_true", help="explicit packages: lint/tests only, omit tree/fmt during edits")
    parser.add_argument("--plan", action="store_true")
    args = parser.parse_args()
    print("dev-check: EDIT FEEDBACK ONLY; run scripts/gate.sh for qualification", flush=True)
    paths = changed_paths(args.base)
    by_dir, deps = changes.workspace()
    try:
        steps = commands(args, paths, by_dir, deps)
    except ValueError as error:
        parser.error(str(error))
    head = git("rev-parse", "HEAD").decode().strip()
    dirty = bool(git("status", "--porcelain"))
    print(f"dev-check: head={head} dirty={str(dirty).lower()} base={args.base}", flush=True)
    print(f"dev-check: changed paths={len(paths) if paths is not None else 'unknown'}", flush=True)
    if args.quick:
        print("dev-check: --quick runs selected lint/tests only; tree checks and formatting omitted", flush=True)
    if not args.plan and any("nextest" in cmd for cmd in steps):
        if subprocess.run(["cargo", "nextest", "--version"], cwd=ROOT, capture_output=True).returncode:
            parser.error("install the test runner with: cargo install cargo-nextest --locked")
    total = time.monotonic()
    for cmd in steps:
        print(f"dev-check: {shlex.join(cmd)}", flush=True)
        if args.plan:
            continue
        began = time.monotonic()
        result = subprocess.run(cmd, cwd=ROOT)
        print(f"dev-check: {time.monotonic() - began:.3f}s exit={result.returncode}", flush=True)
        if result.returncode:
            return result.returncode if result.returncode > 0 else 128 - result.returncode
    print(f"dev-check: {'plan' if args.plan else 'feedback'} complete in {time.monotonic() - total:.3f}s; "
          "NOT a gate, coverage, capability or review sign-off", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
