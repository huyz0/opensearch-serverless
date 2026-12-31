#!/usr/bin/env python3
"""Tests a serverless node's request counts, idle and depth on a build
without the `stock` feature (ADR 0218, docs/specs/no-stock-test-run).

Every other test run builds `--all-features`, so code behind
`cfg(not(feature = "stock"))` would ship untested by them. This runs
`cargo test -p oss-node` with every oss-node feature on except `stock`
(read from `cargo metadata`, so a new feature is included without an edit
here), limited to:

- every `enforced` row of docs/request-budgets.md whose gate is an oss-node
  test: the request-count and round-trip depth gates, the idle-hour rows
  among them, found by the same table parser `check-budgets.py` uses;
- the whole targets in WHOLE: the idle week and the request-count soaks
  that are not table rows.

It refuses to start when a chosen feature, or a workspace crate depending
on oss-node, turns `stock` on. It then requires every named gate to have
run and passed in its own test binary, under its own module, so a gate
that a `cfg` hides, a renamed function or a filter that matched nothing
fails the step instead of passing it with zero tests.

`--plan` prints the commands and the gates without running them.
`--self-test` checks the selection and the run check on made-up inputs;
every run does it first.

Cannot catch: a request added behind `cfg(feature = "stock")` (the
`--all-features` runs test that build), or a cost no gate here measures.
"""
import importlib.util
import json
import os
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
CRATE = "crates/node"
PACKAGE = "oss-node"
OFF = {"default", "stock"}
# Request-count and idle tests of oss-node that are not table rows, run whole.
WHOLE = ["virtual_idle", "bucket_cost", "bucket_takeover_cost", "commit_cost"]
# The gates one test process runs at once.
THREADS = 2
# Gates that each start a whole replication fleet: they run one at a time in
# their own process, since two of them beside each other spent the 3 GiB
# memory cap ("memory allocation of 25165824 bytes failed").
SOLO = ["followers_of_one_leader_bucket_share_a_read_a_round",
        "follower_nodes_of_one_leader_bucket_pull_it_from_its_poller"]
RUNNING = re.compile(r"^\s*Running (?:unittests )?(\S+)")
ANSI = re.compile(r"\x1b\[[0-9;]*m")
RESULT = re.compile(r"^test (\S+) \.\.\. (ok|FAILED|ignored)")
# One test thread prints a test's name before it runs, so the node logs it
# writes meanwhile come between the name and its result: the name opens a
# pending test, and a later line that is only its result closes it.
STARTED = re.compile(r"^test (\S+) \.\.\. ")
BARE = re.compile(r"^(ok|FAILED|ignored)$")


def _budgets():
    spec = importlib.util.spec_from_file_location("check_budgets", ROOT / "scripts" / "check-budgets.py")
    module = importlib.util.module_from_spec(spec)
    sys.path.insert(0, str(ROOT / "scripts"))
    spec.loader.exec_module(module)
    return module


def gates(table, targets):
    """The (target, module, fn) of oss-node's enforced rows, and problems.

    `module` is the gate's module path inside a `tests/<dir>/` target, or
    None for a file directly under `tests/`."""
    budgets = _budgets()
    problems = []
    found = []
    for n, key, status, gate in budgets.rows(table, problems):
        if status != "enforced":
            continue
        m = budgets.GATE.fullmatch(gate)
        if not m or not m.group(1).startswith(f"{CRATE}/tests/"):
            continue
        rest = m.group(1)[len(f"{CRATE}/tests/"):]
        target = rest.split("/", 1)[0].removesuffix(".rs")
        inner = rest.split("/", 1)[1] if "/" in rest else ""
        # A file in a module's own directory is that module's child:
        # `a/b.rs` is libtest's `a::b`.
        module = inner.removesuffix(".rs").replace("/", "::") if inner and inner != "main.rs" else None
        if target not in targets:
            problems.append(f"request-budgets.md:{n} {key}: {m.group(1)} is in no {PACKAGE} test target")
            continue
        if (target, module, m.group(2)) not in found:
            found.append((target, module, m.group(2)))
    return found, problems


def unrun(output, wanted, whole):
    """The gates that did not pass in their own binary, and the whole targets that ran nothing."""
    passed = {}
    target = None
    pending = None
    for line in output.splitlines():
        line = ANSI.sub("", line)
        m = RUNNING.match(line)
        if m:
            parts = m.group(1).replace("\\", "/").split("/")
            target = parts[1].removesuffix(".rs") if len(parts) > 1 and parts[0] == "tests" else None
            passed.setdefault(target, set())
            continue
        m = RESULT.match(line)
        if m:
            pending = None
            if m.group(2) == "ok" and target is not None:
                passed[target].add(m.group(1))
            continue
        m = STARTED.match(line)
        if m:
            pending = m.group(1)
            continue
        m = BARE.match(line.strip())
        if m and pending is not None:
            if m.group(1) == "ok" and target is not None:
                passed[target].add(pending)
            pending = None
    missing = [f"{t}::{f} did not run and pass" for t, mod, f in wanted
               if not any(_names(name, mod, f) for name in passed.get(t, set()))]
    missing += [f"{t} ran no test" for t in whole if not passed.get(t)]
    return missing


def _names(name, module, fn):
    """Whether libtest's `name` is gate `fn` of `module` (None: the binary's own file)."""
    if not (name == fn or name.endswith(f"::{fn}")):
        return False
    return module is None or name.startswith(f"{module}::")


def self_test():
    targets = {"it", "idle_hour"}
    head = "| Objective | Case | Budget | Bound | Status | Gate |\n|---|---|---|---|---|---|\n"
    table = head + (
        "| `search.cold.requests` | x | 2 | exact | enforced | `crates/node/tests/it/budgets.rs::a_cold_search` |\n"
        "| `idle.hour.requests` | x | 0 | exact | enforced | `crates/node/tests/idle_hour.rs::an_idle_hour` |\n"
        "| `meta.create.requests` | x | 3 | exact | enforced | `crates/meta/tests/d.rs::create` |\n"
        "| `ask.requests` | x | 1 | exact | enforced | `crates/node/tests/it/route/ask.rs::an_ask` |\n"
        "| `later.requests` | x | 1 | max | blocked | not ported |\n")
    bad = []
    got, problems = gates(table, targets)
    if got != [("it", "budgets", "a_cold_search"), ("idle_hour", None, "an_idle_hour"),
               ("it", "route::ask", "an_ask")] or problems:
        bad.append(f"selection: {got} {problems}")
    _, problems = gates(table.replace("tests/idle_hour.rs", "tests/gone.rs"), targets)
    if not problems:
        bad.append("a gate in no test target was accepted")
    ran = ("     Running tests/it/main.rs (target/debug/deps/it-1)\n"
           "test budgets::a_cold_search ... ok\n"
           "test route::ask::an_ask ... ok\n"
           "     Running tests/idle_hour.rs (target/debug/deps/idle_hour-2)\n"
           "test an_idle_hour ... ok\n"
           "     Running tests/virtual_idle.rs (target/debug/deps/virtual_idle-3)\n"
           "test a_week ... ok\n")
    wanted = [("it", "budgets", "a_cold_search"), ("idle_hour", None, "an_idle_hour"),
              ("it", "route::ask", "an_ask")]
    for clean, why in [
        (ran, "a clean run"),
        (ran.replace("     Running tests/it", "\x1b[1m\x1b[92m     Running\x1b[0m tests/it"), "a coloured header"),
        (ran.replace("tests/idle_hour.rs", "tests\\idle_hour.rs"), "a Windows path"),
        (ran.replace("an_idle_hour ... ok", "an_idle_hour ... {\"level\":\"WARN\"}\n{\"level\":\"WARN\"}\nok"),
         "a result after the logs of a test run alone"),
    ]:
        if unrun(clean, wanted, ["virtual_idle"]):
            bad.append(f"{why} was refused: {unrun(clean, wanted, ['virtual_idle'])}")
    for planted, why in [
        (ran.replace("an_idle_hour ... ok", "an_idle_hour ... FAILED"), "a failed gate"),
        (ran.replace("test an_idle_hour ... ok\n", ""), "a gate that never ran"),
        (ran.replace("tests/idle_hour.rs", "tests/other.rs"), "a gate that ran in another binary"),
        (ran.replace("test a_week ... ok\n", ""), "a whole target that ran nothing"),
        (ran.replace("an_idle_hour ... ok", "an_idle_hour ... {\"level\":\"WARN\"}\nFAILED"),
         "a test run alone that failed after its logs"),
        (ran.replace("an_idle_hour ... ok", "an_idle_hour ... {\"level\":\"WARN\"}"), "a test run alone with no result"),
        (ran.replace("budgets::a_cold_search", "other::a_cold_search"), "a gate's name in another module"),
        (ran.replace("route::ask::an_ask", "route::other::an_ask"), "a nested gate's name in a sibling module"),
    ]:
        if not unrun(planted, wanted, ["virtual_idle"]):
            bad.append(f"{why} was accepted")
    if solo_problems(wanted, ["an_idle_hour"]) or not solo_problems(wanted, ["gone"]):
        bad.append("a solo gate that is no gate was not told from one that is")
    if not stock_reached({"stock": [], "a": ["b"], "b": ["stock"]}, ["a"]) or stock_reached({"stock": [], "a": []}, ["a"]):
        bad.append("a feature turning `stock` on was not told from one that does not")
    print("\n".join(bad) if bad else "no-stock-tests: self-test ok (16 cases)")
    return 1 if bad else 0


def solo_problems(wanted, solo):
    """A problem for each solo name that names no gate, so a rename is caught."""
    names = {f for _, _, f in wanted}
    return [f"solo gate {f} is no enforced gate" for f in solo if f not in names]


def commands(base, wanted):
    """The test commands: the shared gates two at a time, then the solo gates one at a time."""
    shared = sorted({f for _, _, f in wanted} - set(SOLO))
    named = sorted({t for t, _, f in wanted if f not in SOLO})
    solo_targets = sorted({t for t, _, f in wanted if f in SOLO})
    skips = [a for f in SOLO for a in ("--skip", f)]
    cmds = [base + [a for t in named for a in ("--test", t)] + ["--", f"--test-threads={THREADS}"] + skips + shared]
    if solo_targets:
        cmds.append(base + [a for t in solo_targets for a in ("--test", t)] + ["--", "--test-threads=1"] + SOLO)
    return cmds + [base + [a for t in WHOLE for a in ("--test", t)]]


def metadata():
    out = subprocess.run(["cargo", "metadata", "--no-deps", "--format-version", "1"],
                         cwd=ROOT, check=True, capture_output=True, text=True).stdout
    packages = json.loads(out)["packages"]
    package = next(p for p in packages if p["name"] == PACKAGE)
    features = sorted(f for f in package["features"] if f not in OFF)
    targets = {t["name"] for t in package["targets"] if "test" in t["kind"]}
    problems = [] if "stock" in package["features"] else [f"{PACKAGE} declares no `stock` feature"]
    problems += stock_reached(package["features"], features)
    problems += [f"{p['name']} depends on {PACKAGE} with `stock` on" for p in packages
                 for d in p["dependencies"] if d["name"] == PACKAGE and "stock" in d.get("features", [])]
    return problems, features, targets


def stock_reached(declared, chosen):
    """A problem for each chosen feature that turns `stock` on."""
    problems = []
    for start in chosen:
        seen, todo = set(), [start]
        while todo:
            f = todo.pop()
            if f in seen or f not in declared:
                continue
            seen.add(f)
            todo += declared[f]
        if "stock" in seen:
            problems.append(f"feature `{start}` turns `stock` on, so a run without `stock` cannot be built")
    return problems


def run(cmd):
    """Runs cmd, echoing its output, and returns (status, output)."""
    print("no-stock-tests: " + " ".join(cmd), flush=True)
    env = {**os.environ, "CARGO_TERM_COLOR": "never"}
    proc = subprocess.Popen(cmd, cwd=ROOT, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    lines = []
    for line in proc.stdout:
        sys.stdout.write(line)
        lines.append(line)
    return proc.wait(), "".join(lines)


def main():
    status = self_test()
    if status or "--self-test" in sys.argv:
        return status
    refused, features, targets = metadata()
    wanted, problems = gates((ROOT / "docs/request-budgets.md").read_text(encoding="utf-8"), targets)
    problems += refused + [f"{t} is no {PACKAGE} test target" for t in WHOLE if t not in targets]
    problems += solo_problems(wanted, SOLO)
    if problems:
        print("\n".join(problems), file=sys.stderr)
        return 1
    base = ["cargo", "test", "--locked", "-p", PACKAGE, "--no-default-features", "--features", ",".join(features)]
    named = sorted({t for t, _, _ in wanted})
    # One process runs every gate of a target, under the runner's memory cap
    # (scripts/memcap-runner.sh); several gates start whole clusters, so two
    # at a time, and the SOLO gates alone.
    cmds = commands(base, wanted)
    if "--plan" in sys.argv:
        for cmd in cmds:
            print(" ".join(cmd))
        print(f"no-stock-tests: {len(wanted)} gates in {len(named)} targets, and {len(WHOLE)} whole targets")
        return 0
    output = ""
    for cmd in cmds:
        status, out = run(cmd)
        output += out
        if status:
            return status
    missing = unrun(output, wanted, WHOLE)
    if missing:
        print("no-stock-tests: " + "\n".join(missing), file=sys.stderr)
        return 1
    print(f"no-stock-tests: ok, {len(wanted)} gates and {len(WHOLE)} whole targets without `stock`")
    return 0


if __name__ == "__main__":
    sys.exit(main())
