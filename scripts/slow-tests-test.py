#!/usr/bin/env python3
"""Exercise slow-tier selection with two modules in one test binary, without a build."""
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import unittest

HERE = pathlib.Path(__file__).resolve().parent


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open('w', encoding='utf-8', newline='\n') as output:
        output.write(text)


CARGO = '''import json, os, sys
args = sys.argv[1:]
with open(os.environ['CALLS'], 'a') as out:
    out.write(json.dumps(args) + '\\n')
target = args[args.index('--test') + 1] if '--test' in args else 'shared'
names = ['selected'] if target == 'z' else ['slow::selected', 'manual::selected']
if '--list' in args:
    print('\\n'.join(name + ': test' for name in names))
    sys.exit(0)
filters = args[args.index('--') + 1:] if '--' in args else []
selected = [name for name in names if not any(not f.startswith('-') for f in filters)
            or any(name == f if '--exact' in filters else f in name for f in filters if not f.startswith('-'))]
for name in selected:
    with open(os.environ['SEEN'], 'a') as out:
        out.write(name + '\\n')
    if name.startswith('manual::') and not os.environ.get('OSS_EXPORT_PROOF_DIR'):
        sys.exit(17)
sys.exit(int(os.environ.get('TEST_STATUS', '0')))
'''


class SlowTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = pathlib.Path(self.tmp.name)
        write(self.root / 'Cargo.toml', '[workspace]\nmembers = ["crates/demo"]\nresolver = "2"\n')
        for name in ('slow-tests.sh', 'slow-tests.py', 'lib/py.sh'):
            if (HERE / name).exists():
                write(self.root / 'scripts' / name, (HERE / name).read_text(encoding='utf-8'))
        write(self.root / 'crates/demo/Cargo.toml', '[package]\nname = "demo"\nversion = "0.0.0"\n')
        write(self.root / 'crates/demo/tests/shared/main.rs', 'mod slow;\nmod manual;\n')
        write(self.root / 'crates/demo/tests/shared/slow.rs', '#[test]\n#[ignore = "slow"]\nfn selected() {}\n')
        write(self.root / 'crates/demo/tests/shared/manual.rs', '#[test]\n#[ignore = "run by hand with OSS_EXPORT_PROOF_DIR"]\nfn selected() { assert!(std::env::var_os("OSS_EXPORT_PROOF_DIR").is_some()); }\n')
        write(self.root / 'bin/cargo.py', CARGO)
        write(self.root / 'bin/cargo', '#!/usr/bin/env bash\nexec "$FIXTURE_PYTHON" "$0.py" "$@"\n')
        (self.root / 'bin/cargo').chmod(0o755)
        self.env = {**os.environ, 'PATH': f'{self.root / "bin"}{os.pathsep}{os.environ["PATH"]}',
                    'FIXTURE_PYTHON': sys.executable, 'CALLS': str(self.root / 'calls'),
                    'SEEN': str(self.root / 'seen')}
        self.env.pop('OSS_EXPORT_PROOF_DIR', None)

    def run_tier(self, *args):
        return subprocess.run([shutil.which('bash') or 'bash', 'scripts/slow-tests.sh', *args],
                              cwd=self.root, env=self.env, text=True, capture_output=True, timeout=15)

    def test_two_modules_select_only_the_explicit_slow_test(self):
        result = self.run_tier()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual((self.root / 'seen').read_text(), 'slow::selected\n')
        calls = [json.loads(line) for line in (self.root / 'calls').read_text().splitlines()]
        self.assertIn('--exact', calls[-1])
        self.assertIn('slow::selected', calls[-1])
        manual = subprocess.run(['cargo', 'test', '--', '--ignored', '--exact', 'manual::selected'],
                                cwd=self.root, env={**self.env, 'OSS_EXPORT_PROOF_DIR': 'fixture'},
                                text=True, capture_output=True, timeout=15)
        self.assertEqual(manual.returncode, 0, manual.stdout + manual.stderr)
        self.assertEqual((self.root / 'seen').read_text(), 'slow::selected\nmanual::selected\n')

    def test_list_names_exact_tests_without_running_cargo(self):
        result = self.run_tier('--list')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, 'demo shared slow::selected\n')
        self.assertFalse((self.root / 'calls').exists())

    def test_a_missing_compiled_test_is_a_failure_not_an_empty_green(self):
        path = self.root / 'crates/demo/tests/shared/slow.rs'
        path.write_text(path.read_text().replace('fn selected', 'fn absent'))
        result = self.run_tier()
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse((self.root / 'seen').exists())

    def test_mixed_ignore_reasons_in_one_file_still_fail(self):
        path = self.root / 'crates/demo/tests/shared/slow.rs'
        path.write_text(path.read_text() + '\n#[test]\n#[ignore = "manual"]\nfn other() {}\n')
        self.assertNotEqual(self.run_tier().returncode, 0)

    def test_test_failure_propagates(self):
        self.env['TEST_STATUS'] = '1'
        write(self.root / 'crates/demo/tests/z.rs', '#[test]\n#[ignore = "slow"]\nfn selected() {}\n')
        self.assertNotEqual(self.run_tier().returncode, 0)
        self.assertEqual((self.root / 'seen').read_text(), 'slow::selected\nselected\n')


if __name__ == '__main__':
    unittest.main()
