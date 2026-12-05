#!/usr/bin/env python3
"""Planted regressions for edit feedback, mutation profiles and timing reports."""
import importlib.util
import os
import pathlib
import subprocess
import tempfile
import unittest
from unittest.mock import patch

HERE = pathlib.Path(__file__).resolve().parent


def fixture_env():
    return {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}


def write_lf(path, text):
    with path.open("w", encoding="utf-8", newline="\n") as output:
        output.write(text)


def load(name):
    spec = importlib.util.spec_from_file_location(name, HERE / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


dev = load("dev-check")
timing = load("test-timings")


class Feedback(unittest.TestCase):
    def test_git_inputs_include_branch_index_worktree_deletions_and_untracked(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            def git(*args):
                return subprocess.check_output(["git", *args], cwd=root, env=fixture_env(), stderr=subprocess.DEVNULL)
            git("init", "-q")
            git("config", "user.email", "test@example.invalid")
            git("config", "user.name", "test")
            for name in ("committed", "staged", "unstaged", "deleted", "cancelled", "moved-old", "staged-old"):
                write_lf(root / name, f"base-{name}")
            git("add", ".")
            git("commit", "-qm", "base")
            git("branch", "baseline")
            write_lf(root / "committed", "branch")
            git("mv", "moved-old", "moved-new")
            git("commit", "-qam", "branch")
            write_lf(root / "staged", "index")
            git("add", "staged")
            write_lf(root / "cancelled", "index")
            git("add", "cancelled")
            write_lf(root / "cancelled", "base-cancelled")
            git("mv", "staged-old", "staged-new")
            write_lf(root / "unstaged", "worktree")
            (root / "deleted").unlink()
            write_lf(root / "untracked name", "new")
            with patch.object(dev, "ROOT", root), patch.dict(os.environ, fixture_env(), clear=True):
                self.assertEqual(dev.changed_paths("baseline"),
                                 ["cancelled", "committed", "deleted", "moved-new", "moved-old",
                                  "staged", "staged-new", "staged-old", "unstaged", "untracked name"])
                self.assertIsNone(dev.changed_paths("missing"))

    def test_selection_keeps_dependents_and_falls_back_broadly(self):
        from argparse import Namespace
        args = Namespace(package=[], test=None, filter=None, quick=False)
        dirs = {"types": "oss-types", "node": "oss-node"}
        deps = {"oss-types": set(), "oss-node": {"oss-types"}}
        steps = dev.commands(args, ["crates/types/src/lib.rs"], dirs, deps)
        self.assertIn(["-p", "oss-node", "-p", "oss-types"],
                      [cmd[4:8] for cmd in steps if cmd[:2] == ["cargo", "clippy"]])
        for paths in (None, [], ["Cargo.lock"], ["fixtures/shared.json"], ["new-input"]):
            self.assertTrue(any("--workspace" in cmd for cmd in dev.commands(args, paths, dirs, deps)))
        self.assertEqual(len(dev.commands(args, ["docs/ci.md"], dirs, deps)), 2)
        args.test = "it"
        with self.assertRaises(ValueError):
            dev.commands(args, [], dirs, deps)

    def test_quick_feedback_keeps_selected_lint_tests_and_requires_explicit_scope(self):
        from argparse import Namespace
        args = Namespace(package=[], test=None, filter=None, quick=True)
        with self.assertRaises(ValueError):
            dev.commands(args, ["docs/ci.md"], {}, {"oss-types": set()})
        args.package = ["oss-types"]
        quick = dev.commands(args, [], {}, {"oss-types": set()})
        args.quick = False
        normal = dev.commands(args, [], {}, {"oss-types": set()})
        self.assertEqual(quick, normal[2:])
        self.assertEqual([cmd[:2] for cmd in quick], [["cargo", "clippy"], ["cargo", "nextest"], ["cargo", "test"]])
        args.filter = "--ignored"
        with self.assertRaises(ValueError):
            dev.commands(args, [], {}, {"oss-types": set()})

    def test_failure_stops_feedback_without_running_the_gate(self):
        args = ["dev-check.py", "-p", "oss-types"]
        outputs = [subprocess.CompletedProcess([], 0), subprocess.CompletedProcess([], 0),
                   subprocess.CompletedProcess([], 17)]
        with patch("sys.argv", args), patch.object(dev, "changed_paths", return_value=[]), \
             patch.object(dev.changes, "workspace", return_value=({}, {"oss-types": set()})), \
             patch.object(dev, "git", return_value=b"head"), \
             patch.object(dev.subprocess, "run", side_effect=outputs) as run:
            self.assertEqual(dev.main(), 17)
        self.assertFalse(any("scripts/gate.sh" in call.args[0] for call in run.call_args_list))
        self.assertFalse(any("clippy" in call.args[0] for call in run.call_args_list))

    def test_gate_preserves_failure_and_commands(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            (root / "scripts/lib").mkdir(parents=True)
            (root / "bin").mkdir()
            write_lf(root / "scripts/gate.sh", (HERE / "gate.sh").read_text())
            write_lf(root / "scripts/lib/py.sh", "")
            fake = root / "bin/cargo"
            write_lf(fake, "#!/bin/sh\nexit 17\n")
            fake.chmod(0o755)
            subprocess.run(["git", "init", "-q"], cwd=root, env=fixture_env(), check=True)
            env = {**fixture_env(), "PATH": f"{root / 'bin'}{os.pathsep}{os.environ['PATH']}"}
            result = subprocess.run(["bash", "scripts/gate.sh"], cwd=root, env=env,
                                    capture_output=True, text=True)
            self.assertEqual(result.returncode, 17)
            self.assertIn("exit=17  cargo fmt --check", result.stdout)
            self.assertNotIn("gate: ok", result.stdout)
            for sig, status in (("HUP", 129), ("INT", 130), ("TERM", 143)):
                write_lf(fake, f'#!/bin/sh\nkill -{sig} "$PPID"\nexit 0\n')
                result = subprocess.run(["bash", "scripts/gate.sh"], cwd=root, env=env,
                                        capture_output=True, text=True)
                self.assertEqual(result.returncode, status)
                self.assertIn(f"exit={status}  cargo fmt --check", result.stdout)
                self.assertNotIn("gate: ok", result.stdout)

    def test_timed_gate_keeps_full_qualification_sequence(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            (root / "scripts/lib").mkdir(parents=True)
            (root / "bin").mkdir()
            write_lf(root / "scripts/gate.sh", (HERE / "gate.sh").read_text())
            write_lf(root / "scripts/lib/py.sh", 'py() { printf "py %s\\n" "$*" >> "$CALLS"; }\n')
            for name, content in {
                "bin/cargo": 'printf "cargo %s\\n" "$*" >> "$CALLS"\n',
                "scripts/tree-checks.sh": 'echo tree >> "$CALLS"\n',
                "scripts/coverage.sh": 'printf "coverage %s\\n" "$*" >> "$CALLS"\nexit "${COVERAGE_EXIT:-0}"\n',
            }.items():
                path = root / name
                write_lf(path, "#!/usr/bin/env bash\n" + content)
                path.chmod(0o755)
            subprocess.run(["git", "init", "-q"], cwd=root, env=fixture_env(), check=True)
            calls = root / "calls"
            env = {**fixture_env(), "PATH": f"{root / 'bin'}{os.pathsep}{os.environ['PATH']}", "CALLS": calls.as_posix()}
            for status in (0, 23):
                calls.unlink(missing_ok=True)
                result = subprocess.run(["bash", "scripts/gate.sh"], cwd=root,
                                        env={**env, "COVERAGE_EXIT": str(status)}, capture_output=True, text=True)
                self.assertEqual(result.returncode, status)
                recorded = calls.read_text().splitlines()
                self.assertEqual(len(recorded), 14)
                self.assertEqual(recorded[:3], ["cargo fmt --all --check",
                    "cargo clippy --workspace --all-targets --all-features -- -D warnings",
                    "cargo clippy --workspace --all-targets -- -D warnings"])
                self.assertEqual(sum(line.startswith("cargo check -p oss-node") for line in recorded), 7)
                self.assertEqual(recorded[-4:], ["tree", "py scripts/gen-crate-map.py --check",
                    "cargo doc --workspace --all-features --no-deps --document-private-items",
                    "coverage --fail-under-lines 95"])
                self.assertIn(f"exit={status}  tests + >=95% line coverage", result.stdout)

    def test_report_handles_failure_repeats_ansi_and_partial_logs(self):
        row = "FAIL [ 2.500s] (1/2) oss-example::it preserves_data"
        output = "\n".join(timing.summarize(f"\x1b[31m{row}\x1b[0m\n{row}\n"))
        self.assertIn("Observed 1 distinct test results", output)
        self.assertIn("2.500s FAIL", output)
        self.assertIn("this log is partial", output)
        self.assertIn("No nextest result rows", "\n".join(timing.summarize("build failed")))
        retried = ("TRY 1 FAIL [ 9.000s] (───────) oss-example::it preserves_data\n"
                   "TRY 2 PASS [ 0.100s] (1/2) oss-example::it preserves_data\n"
                   "Summary [ 10s]\n"
                   "FLAKY 2/2 [ 0.100s] (1/2) oss-example::it preserves_data\n")
        output = "\n".join(timing.summarize(retried))
        self.assertIn("9.100s FAIL,PASS", output)
        self.assertIn("observed attempts=2", output)

    def test_mutation_profile_defaults_only_for_nextest_and_preserves_explicit_choice(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            (root / "scripts/lib").mkdir(parents=True)
            (root / "bin").mkdir()
            write_lf(root / "scripts/mutants.sh", (HERE / "mutants.sh").read_text())
            write_lf(root / "scripts/lib/py.sh", (HERE / "lib/py.sh").read_text())
            fake = root / "bin/cargo"
            write_lf(fake, '''#!/usr/bin/env bash
if [ "$*" = "mutants --version" ]; then exit 0; fi
if [ "$*" = "nextest --version" ]; then exit "$NEXTEST_STATUS"; fi
printf '%s\\n' "${NEXTEST_PROFILE-unset}" > "$PROFILE_RECORD"
printf '%s\\n' "$@" > "$ARGS_RECORD"
exit "$MUTANTS_STATUS"
''')
            fake.chmod(0o755)
            clean = {k: v for k, v in fixture_env().items()
                     if k not in ("NEXTEST_PROFILE", "MUTANTS_IN_PLACE", "MUTANTS_BASELINE")}
            env = {**clean, "PATH": f"{root / 'bin'}{os.pathsep}{os.environ['PATH']}",
                   "PROFILE_RECORD": str(root / "profile"), "ARGS_RECORD": str(root / "args")}
            for status, explicit, expected in ((0, None, "mutants"), (0, "ci", "ci"),
                                               (0, "default", "default"), (0, "custom", "custom"),
                                               (0, "", ""), (1, None, "unset"), (1, "ci", "ci")):
                wanted = ["mutants", "--workspace", "--all-features", "--exclude",
                          "crates/*/src/main.rs", "--timeout-multiplier", "3",
                          "--minimum-test-timeout", "60"]
                if status == 0:
                    wanted += ["--test-tool", "nextest"]
                for code in (0, 2):
                    with self.subTest(nextest_status=status, explicit=explicit, result=code):
                        chosen = {**env, "NEXTEST_STATUS": str(status), "MUTANTS_STATUS": str(code)}
                        if explicit is not None:
                            chosen["NEXTEST_PROFILE"] = explicit
                        result = subprocess.run(["bash", "scripts/mutants.sh", "--all"],
                                                cwd=root, env=chosen, capture_output=True, text=True)
                        self.assertEqual(result.returncode, code, result.stdout + result.stderr)
                        self.assertEqual((root / "profile").read_text().strip(), expected)
                        self.assertEqual((root / "args").read_text().splitlines(), wanted)


if __name__ == "__main__":
    unittest.main()
