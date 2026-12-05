#!/usr/bin/env python3
"""Exercise the real mutation wrapper with isolated, bounded command fixtures."""
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import unittest

HERE = pathlib.Path(__file__).resolve().parent


def fixture_env():
    # Hooks export repository paths; the fixture owns a separate repository.
    return {key: value for key, value in os.environ.items()
            if not key.startswith(("GIT_", "MUTANTS_", "CARGO_MUTANTS_"))}


def write(path, content):
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", encoding="utf-8", newline="\n") as output:
        output.write(content)


CARGO = r'''
import json, os, pathlib, shutil, sys
args = sys.argv[1:]
with open(os.environ["CALLS"], "a") as output:
    output.write(json.dumps(["cargo", *args]) + "\n")
if "--version" in args:
    sys.exit(0)
if "--list" in args:
    print("first mutant\nsecond mutant\nthird mutant")
    sys.exit(0)
if os.environ.get("EARLY_EXIT") != "1":
    root = pathlib.Path(args[args.index("--output") + 1] if "--output" in args
                        else os.environ.get("CARGO_MUTANTS_OUTPUT", "."))
    target = root / "mutants.out"
    if target.exists():
        shutil.rmtree(root / "mutants.out.old", ignore_errors=True)
        target.rename(root / "mutants.out.old")
    target.mkdir(parents=True)
    for outcome, count in json.loads(os.environ["OUTCOMES"]).items():
        (target / (outcome + ".txt")).write_text("mutant\n" * count)
sys.exit(int(os.environ["CARGO_STATUS"]))
'''

TIMEOUT = r'''
import json, os, subprocess, sys
with open(os.environ["CALLS"], "a") as output:
    output.write(json.dumps(["timeout", *sys.argv[1:]]) + "\n")
result = subprocess.run(sys.argv[2:])
sys.exit(124 if os.environ.get("OUTER_TIMEOUT") == "1" else result.returncode)
'''


class Mutants(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = pathlib.Path(self.tmp.name)
        for name in ("mutants.sh", "mutants-plan.py", "lib/py.sh"):
            write(self.root / "scripts" / name, (HERE / name).read_text(encoding="utf-8"))
        write(self.root / "src/lib.rs", "fn value() -> bool { false }\n")
        self.git("init", "-q")
        self.git("config", "user.email", "test@example.invalid")
        self.git("config", "user.name", "test")
        self.git("add", ".")
        self.git("commit", "-qm", "base")
        self.git("branch", "baseline")
        write(self.root / "src/lib.rs", "fn value() -> bool { true }\n")
        self.git("commit", "-qam", "change")
        for name, program in (("cargo", CARGO), ("timeout", TIMEOUT)):
            path = self.root / "bin" / name
            write(path.with_suffix(".py"), program)
            write(path, '#!/usr/bin/env bash\nexec "$FIXTURE_PYTHON" "$0.py" "$@"\n')
            path.chmod(0o755)
        self.calls = self.root / "calls"

    def git(self, *args):
        return subprocess.run(["git", *args], cwd=self.root, env=fixture_env(), check=True,
                              capture_output=True)

    def run_wrapper(self, status=0, outcomes=None, outer=False, early=False, mode="--pr", **extra):
        env = {**fixture_env(), "PATH": f"{self.root / 'bin'}{os.pathsep}{os.environ['PATH']}",
               "CALLS": str(self.calls), "MUTANTS_BASE": "baseline",
               "FIXTURE_PYTHON": sys.executable,
               "TMPDIR": str(self.root), "OUTCOMES": json.dumps(outcomes or {}),
               "CARGO_STATUS": str(status), "OUTER_TIMEOUT": str(int(outer)),
               "EARLY_EXIT": str(int(early)), **extra}
        args = [shutil.which("bash") or "bash", "scripts/mutants.sh"]
        if mode:
            args.append(mode)
        return subprocess.run(args, cwd=self.root, env=env, capture_output=True, text=True,
                              timeout=15)

    def recorded(self):
        return [json.loads(line) for line in self.calls.read_text().splitlines()]

    def test_outer_timeout_with_observed_miss_fails(self):
        result = self.run_wrapper(outer=True, outcomes={"caught": 1, "missed": 2})
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn("mutants: missed 2", result.stdout)
        self.assertIn("::error::", result.stdout)

    def test_outer_timeout_without_miss_keeps_bounded_warning(self):
        result = self.run_wrapper(outer=True, outcomes={"caught": 2, "timeout": 1})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("ran out of time", result.stdout)
        self.assertIn("mutants: tested 3 of 3", result.stdout)
        timed = next(call for call in self.recorded() if call[0] == "timeout")
        self.assertEqual(timed[:4], ["timeout", "7m", "cargo", "mutants"])
        self.assertIn("--all-features", timed)
        self.assertIn("--in-diff", timed)
        self.assertIn("--shard", timed)

    def test_timeout_before_output_does_not_report_old_miss_or_success(self):
        write(self.root / "mutants.out/missed.txt", "old missed mutant\n")
        write(self.root / "mutants.out/caught.txt", "old caught mutant\n")
        result = self.run_wrapper(outer=True, early=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("mutants: missed 0", result.stdout)
        self.assertIn("mutants: caught 0", result.stdout)
        self.assertIn("mutants: tested 0 of 3", result.stdout)
        self.assertIn("ran out of time", result.stdout)

    def test_output_environment_cannot_substitute_stale_evidence(self):
        stale = self.root / "custom output"
        write(stale / "mutants.out/missed.txt", "old missed mutant\n")
        result = self.run_wrapper(outer=True, outcomes={"caught": 1},
                                  CARGO_MUTANTS_OUTPUT=str(stale))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("mutants: caught 1", result.stdout)
        self.assertIn("mutants: missed 0", result.stdout)
        timed = next(call for call in self.recorded() if call[0] == "timeout")
        self.assertNotEqual(pathlib.Path(timed[timed.index("--output") + 1]), stale)

    def test_pr_non_timeout_statuses_are_preserved(self):
        for status, outcomes, expected in ((0, {"caught": 3}, 0), (2, {"missed": 1}, 2),
                                           (3, {"timeout": 1}, 0),
                                           (3, {"timeout": 1, "missed": 1}, 2), (1, {}, 1)):
            with self.subTest(status=status, outcomes=outcomes):
                result = self.run_wrapper(status=status, outcomes=outcomes)
                self.assertEqual(result.returncode, expected, result.stdout + result.stderr)

    def test_local_and_nightly_statuses_and_default_output_stay_intact(self):
        for mode in ("", "--all"):
            for status, outcomes, expected in ((0, {"caught": 1}, 0), (2, {"missed": 1}, 2),
                                               (3, {"timeout": 1}, 0),
                                               (3, {"timeout": 1, "missed": 1}, 2), (4, {}, 4)):
                with self.subTest(mode=mode, status=status, outcomes=outcomes):
                    shutil.rmtree(self.root / "mutants.out", ignore_errors=True)
                    shutil.rmtree(self.root / "mutants.out.old", ignore_errors=True)
                    result = self.run_wrapper(status=status, outcomes=outcomes, mode=mode)
                    self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
                    self.assertTrue((self.root / "mutants.out").is_dir())
        self.assertFalse(any("--output" in call or call[0] == "timeout" for call in self.recorded()))

    def test_no_rust_diff_never_launches_a_shard(self):
        result = self.run_wrapper(MUTANTS_BASE="HEAD")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("no Rust changes", result.stdout)
        self.assertFalse(any(call[0] == "timeout" for call in self.recorded()))


if __name__ == "__main__":
    unittest.main()
