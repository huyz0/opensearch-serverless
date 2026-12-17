#!/usr/bin/env python3
"""Select exact explicitly slow tests; manual ignored tests stay manual."""
import argparse
import collections
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
IGNORE = re.compile(r'(?m)^[ \t]*#\[\s*ignore(?:\s*=\s*"([^"]*)")?\s*\]')
FUNCTION = re.compile(r'(?:\s|//[^\n]*|#\[[^\n]*\])*(?:pub\s+)?(?:async\s+)?fn\s+([a-zA-Z_][a-zA-Z_0-9]*)\s*\(')


def plan():
    """Normal tests/<target>.rs and tests/<target>/<module>.rs layouts."""
    selected = collections.defaultdict(set)
    for path in sorted((ROOT / 'crates').glob('*/tests/**/*.rs')):
        source = path.read_text(encoding='utf-8')
        attributes = list(IGNORE.finditer(source))
        if not any(a[1] == 'slow' for a in attributes):
            continue
        if any(a[1] != 'slow' for a in attributes):
            raise ValueError(f'{path.relative_to(ROOT)} mixes slow tests with other ignored ones')
        crate_dir = next(p for p in path.parents if (p / 'Cargo.toml').is_file())
        package = re.search(r'(?m)^name\s*=\s*"([^"]+)"', (crate_dir / 'Cargo.toml').read_text(encoding='utf-8'))
        if package is None:
            raise ValueError(f'no package name in {crate_dir}/Cargo.toml')
        parts = list(path.relative_to(crate_dir / 'tests').with_suffix('').parts)
        target, modules = parts[0], parts[1:]
        if modules and modules[-1] in ('main', 'mod'):
            modules.pop()
        for attribute in attributes:
            function = FUNCTION.match(source, attribute.end())
            if function is None:
                raise ValueError(f'{path.relative_to(ROOT)}: slow attribute has no supported test function')
            selected[package[1], target].add('::'.join([*modules, function[1]]))
    return selected


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--list', action='store_true', help='print package, target and exact test name')
    args = parser.parse_args()
    try:
        selected = plan()
    except ValueError as error:
        print(f'slow-tests: {error}', file=sys.stderr)
        return 1
    if args.list:
        for (package, target), names in sorted(selected.items()):
            for name in sorted(names):
                print(package, target, name)
        return 0
    failed = False
    for (package, target), names in sorted(selected.items()):
        base = ['cargo', 'test', '--locked', '--no-fail-fast', '--all-features',
                '-p', package, '--test', target]
        # Resolve against the actual harness before running: a stale module path
        # or unsupported source layout must not turn into zero successful tests.
        listed = subprocess.run([*base, '--', '--ignored', '--list'], cwd=ROOT,
                                stdout=subprocess.PIPE, text=True)
        available = {line.removesuffix(': test') for line in listed.stdout.splitlines()
                     if line.endswith(': test')}
        missing = names - available
        if listed.returncode or missing:
            print(listed.stdout, end='')
            print(f'slow-tests: {package}/{target}: ignored test discovery failed; missing {sorted(missing)}',
                  file=sys.stderr)
            failed = True
            continue
        print(f'slow-tests: {package}/{target}: {", ".join(sorted(names))}', flush=True)
        # Each binary gets its own names: a manual test in another target may
        # share a name. Keep Cargo's configured runner and every failing target.
        result = subprocess.run([*base, '--', '--ignored', '--exact', *sorted(names)], cwd=ROOT)
        failed |= result.returncode != 0
    if not selected:
        print('slow-tests: none')
    return int(failed)


if __name__ == '__main__':
    sys.exit(main())
