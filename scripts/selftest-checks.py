#!/usr/bin/env python3
"""Proves every check script can fail.

For each check: build a small clean tree in a temporary git repository, show
the check passes on it, then plant one violation and show the check fails.
A check that passes on its planted violation is broken, and this fails.
Run by scripts/gate.sh; add a case whenever a check is added.
"""
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile

HERE = pathlib.Path(__file__).resolve().parent

CLEAN_BODY = "## Intent\nx\n## Alternatives rejected\nx\n## Invariants\nx\n## Evidence\nx\n## Risk tier\nlow\n## Where to look\nx\n"

CLEAN = {
    "Cargo.toml": '[workspace]\nmembers = ["crates/types"]\n\n[workspace.lints.rust]\nunsafe_code = "deny"\n',
    "crates/types/Cargo.toml": '[package]\nname = "oss-types"\n\n[dependencies]\n\n[dev-dependencies]\noss-testkit = { workspace = true }\n\n[lints]\nworkspace = true\n',
    "crates/types/README.md": "# oss-types\n\n## Owns\nIds.\n\n## Depends on\nNothing.\n\n## Entry points\n`src/lib.rs`.\n",
    "crates/types/AGENTS.md": "# notes\n",
    "crates/types/CLAUDE.md": "@AGENTS.md\n",
    "crates/types/src/lib.rs": "//! Ids.\n\n#[test]\nfn ids_are_distinct() {}\n\n#[allow(unsafe_code)]\nfn first(b: &[u8]) -> u8 {\n    // SAFETY: the caller checked b is not empty.\n    unsafe { *b.get_unchecked(0) }\n}\n",
    "crates/reader/Cargo.toml": '[package]\nname = "oss-reader"\n\n[dependencies]\noss-types = { workspace = true }\n\n[lints]\nworkspace = true\n',
    "crates/reader/README.md": "# oss-reader\n\n## Owns\nSearch.\n\n## Depends on\noss-types.\n\n## Entry points\n`src/lib.rs`.\n",
    "crates/reader/AGENTS.md": "# notes\n",
    "crates/reader/CLAUDE.md": "@AGENTS.md\n",
    "AGENTS.md": "Read the `demo` skill.\n",
    ".agents/skills/demo/SKILL.md": "---\nname: demo\ndescription: \"WHAT: A demo. USE WHEN: testing the checks.\"\n---\n\n# Demo\n\n## Enforced by\n\n- `scripts/check-demo.py`.\n",
    ".claude/skills": "../.agents/skills\n",
    "docs/mechanical-gates.md": "| `check-demo.py` | demo |\n",
    "scripts/tree-checks.sh": "check-demo.py\n",
    "scripts/check-demo.py": "",
    "scripts/rustfs-scope.txt": "# none\n",
    "msg.txt": "docs(x): explain a thing\n",
    "title.txt": "docs(x): explain a thing\n",
    "crates/reader/src/lib.rs": '//! Search. Reads "OSS_STORE".\n',
    "crates/node/Cargo.toml": '[package]\nname = "oss-node"\n\n[dependencies]\noss-types = { workspace = true }\n\n[lints]\nworkspace = true\n',
    "crates/node/README.md": "# oss-node\n\n## Owns\nThe node.\n\n## Depends on\noss-types.\n\n## Entry points\n`src/lib.rs`.\n",
    "crates/node/AGENTS.md": "# notes\n",
    "crates/node/CLAUDE.md": "@AGENTS.md\n",
    "crates/node/src/lib.rs": "//! The node.\n",
    "crates/node/port-map.tsv": "rust_path\tkind\tjava_source\tnote\nsrc/lib.rs\tnew\t\tcrate root\nsrc/boot/persisted/node_settings/names.tsv\tnew\t\tdata\n",
    "crates/node/src/boot/persisted/node_settings/names.tsv": "# rows\nOSS_STORE\tserverless.node.store\n",
    "README.md": "See [types](crates/types/README.md).\n",
    "docs/invariants.md": "| Id | Invariant | Evidence |\n|---|---|---|\n| I-1 | ids differ | `ids_are_distinct` |\n| I-2 | later | NOT-YET: no code |\n",
    "docs/specs/ids/SPEC.md": "# Ids\n\n## Acceptance criteria\n\n- AC-1: ids differ\n",
    "docs/specs/ids/VERIFIED.md": "- AC-1: `ids_are_distinct`\n",
    "scripts/risk-paths.txt": "crates/blob/src/**  S3 request pattern\n",
    "scripts/size-baseline.txt": "",
    "scripts/test-binaries.txt": "# none\n",
    "crates/types/port-map.tsv": "rust_path\tkind\tjava_source\tnote\nsrc/lib.rs\tnew\t\tcrate root\n",
    "crates/reader/port-map.tsv": "rust_path\tkind\tjava_source\tnote\nsrc/lib.rs\tport\tserverless/Reader.java@abc\tquery phase\nsrc/shard_files.rs\tnew\t\tfiles\n",
    "body.md": CLEAN_BODY,
    "changed.txt": "crates/reader/src/lib.rs\n",
    "added.txt": "",
    "docs/pack-reference-sources.tsv": "# a list\ncrates/reader/src/shard_files.rs\tsource\t\n",
    "crates/reader/src/shard_files.rs": "//! Files.\nuse oss_format::FileLocation;\n",
    "cov.json": '{"data": [{"files": [{"filename": "/w/crates/types/src/lib.rs", "summary": {"lines": {"count": 1000, "covered": 960}}}]}]}',
    "floors.tsv": "# crate\tfloor\ncrates/types\t96.0\n",
}

MSG = ["check-commit-msg.sh", "msg.txt"]
MSG_CI = ["check-commit-msg.sh", "--ci", "msg.txt"]
PR = ["check-pr.py", "--title", "title.txt", "--body", "body.md", "--changed", "changed.txt", "--added", "added.txt"]

# (check argv, description, files to overwrite or add; None deletes)
FLOORS = ["coverage-floors.py", "cov.json", "--floors", "floors.tsv"]

CASES = [
    (FLOORS, "workspace line coverage under 95%",
     {"cov.json": '{"data": [{"files": [{"filename": "/w/crates/types/src/lib.rs", "summary": {"lines": {"count": 1000, "covered": 949}}}]}]}', "floors.tsv": "# none\n"}),
    (FLOORS, "a crate more than half a point under its floor",
     {"cov.json": '{"data": [{"files": [{"filename": "/w/crates/types/src/lib.rs", "summary": {"lines": {"count": 1000, "covered": 954}}}]}]}'}),
    (["check-layering.py"], "reader depends on a same-layer crate",
     {"crates/reader/Cargo.toml": '[package]\nname = "oss-reader"\n\n[dependencies]\noss-writer = { workspace = true }\n\n[lints]\nworkspace = true\n',
      "crates/writer/Cargo.toml": '[package]\nname = "oss-writer"\n\n[lints]\nworkspace = true\n'}),
    (["check-layering.py"], "test-only crate as a normal dependency",
     {"crates/reader/Cargo.toml": '[package]\nname = "oss-reader"\n\n[dependencies]\noss-testkit = { workspace = true }\n\n[lints]\nworkspace = true\n',
      "crates/testkit/Cargo.toml": '[package]\nname = "oss-testkit"\n'}),
    (["check-layering.py"], "same-layer crate that is not test-only, as a dev-dependency",
     {"crates/types/Cargo.toml": '[package]\nname = "oss-types"\n\n[dev-dependencies]\noss-mem = { workspace = true }\n\n[lints]\nworkspace = true\n'}),
    (["check-layering.py"], "standalone crate's bench names a workspace crate",
     {"crates/chunkjson/bench/Cargo.toml": '[package]\nname = "b"\n\n[dependencies]\nx = { path = "../../rest" }\n'}),
    (["check-layering.py"], "crate with no layer",
     {"crates/extra/Cargo.toml": '[package]\nname = "oss-extra"\n'}),
    (["check-layering.py"], "serverless crate depends on a stock crate",
     {"crates/writer/Cargo.toml": '[package]\nname = "oss-writer"\n\n[dependencies]\noss-stock-wire = { workspace = true }\n\n[lints]\nworkspace = true\n',
      "crates/stock-wire/Cargo.toml": '[package]\nname = "oss-stock-wire"\n\n[lints]\nworkspace = true\n'}),
    (["check-layering.py"], "stock crate depends on a serverless crate",
     {"crates/stock-engine/Cargo.toml": '[package]\nname = "oss-stock-engine"\n\n[dependencies]\noss-meta = { workspace = true }\n\n[lints]\nworkspace = true\n'}),
    (["check-layering.py"], "oss-node names a stock crate without optional",
     {"crates/stock-wire/Cargo.toml": '[package]\nname = "oss-stock-wire"\n\n[lints]\nworkspace = true\n',
      "crates/node/Cargo.toml": '[package]\nname = "oss-node"\n\n[dependencies]\noss-stock-wire = { workspace = true }\n\n[lints]\nworkspace = true\n'}),
    (["check-layering.py"], "stock crate outside a stock- folder",
     {"crates/wire2/Cargo.toml": '[package]\nname = "oss-stock-wire"\n\n[lints]\nworkspace = true\n'}),
    (["check-layering.py"], "serverless crate names a stock crate under another name",
     {"crates/stock-wire/Cargo.toml": '[package]\nname = "oss-stock-wire"\n\n[lints]\nworkspace = true\n',
      "crates/writer/Cargo.toml": '[package]\nname = "oss-writer"\n\n[dependencies]\nwire = { package = "oss-stock-wire", workspace = true }\n\n[lints]\nworkspace = true\n'}),
    (["check-layering.py"], "serverless crate names a stock crate by a dotted key",
     {"crates/stock-wire/Cargo.toml": '[package]\nname = "oss-stock-wire"\n\n[lints]\nworkspace = true\n',
      "crates/writer/Cargo.toml": '[package]\nname = "oss-writer"\n\n[dependencies]\noss-stock-wire.workspace = true\n\n[lints]\nworkspace = true\n'}),
    (["check-layering.py"], "serverless crate names a stock crate in its own table",
     {"crates/stock-wire/Cargo.toml": '[package]\nname = "oss-stock-wire"\n\n[lints]\nworkspace = true\n',
      "crates/writer/Cargo.toml": '[package]\nname = "oss-writer"\n\n[dependencies.oss-stock-wire]\nworkspace = true\n\n[lints]\nworkspace = true\n'}),
    (["check-layering.py"], "serverless crate names a stock crate for one target",
     {"crates/stock-wire/Cargo.toml": '[package]\nname = "oss-stock-wire"\n\n[lints]\nworkspace = true\n',
      "crates/writer/Cargo.toml": '[package]\nname = "oss-writer"\n\n[target.\'cfg(unix)\'.dependencies]\noss-stock-wire = { workspace = true }\n\n[lints]\nworkspace = true\n'}),
    (["check-layering.py"], "oss-node default feature reaches stock",
     {"crates/stock-wire/Cargo.toml": '[package]\nname = "oss-stock-wire"\n\n[lints]\nworkspace = true\n',
      "crates/node/Cargo.toml": '[package]\nname = "oss-node"\n\n[features]\ndefault = ["reader"]\nreader = ["stock"]\nstock = ["dep:oss-stock-wire"]\n\n[dependencies]\noss-stock-wire = { workspace = true, optional = true }\n\n[lints]\nworkspace = true\n'}),
    (["check-layering.py"], "oss-node feature other than stock enables a stock crate",
     {"crates/stock-wire/Cargo.toml": '[package]\nname = "oss-stock-wire"\n\n[lints]\nworkspace = true\n',
      "crates/node/Cargo.toml": '[package]\nname = "oss-node"\n\n[features]\ndefault = []\nreader = ["dep:oss-stock-wire"]\nstock = []\n\n[dependencies]\noss-stock-wire = { workspace = true, optional = true }\n\n[lints]\nworkspace = true\n'}),
    (["check-layering.py"], "crate in a stock- folder without the stock name",
     {"crates/stock-extra/Cargo.toml": '[package]\nname = "oss-mem"\n\n[lints]\nworkspace = true\n'}),
    (["check-crate-layout.py"], "README without Entry points",
     {"crates/types/README.md": "# oss-types\n\n## Owns\nIds.\n\n## Depends on\nNothing.\n"}),
    (["check-crate-layout.py"], "crate without AGENTS.md", {"crates/types/AGENTS.md": None}),
    (["check-crate-layout.py"], "crate opting out of workspace lints",
     {"crates/types/Cargo.toml": '[package]\nname = "oss-types"\n'}),
    (["check-module-size.py"], "1,001-line file", {"crates/types/src/big.rs": "// x\n" * 1001}),
    (["check-module-size.py"], "501-line file not on the baseline", {"crates/types/src/big.rs": "// x\n" * 501}),
    (["check-module-size.py"], "baselined file grew",
     {"crates/types/src/big.rs": "// x\n" * 520, "scripts/size-baseline.txt": "crates/types/src/big.rs 510\n"}),
    (["check-s3-access.py"], "S3 client outside oss-blob",
     {"crates/reader/Cargo.toml": '[package]\nname = "oss-reader"\n\n[dependencies]\naws-sdk-s3 = "1"\n\n[lints]\nworkspace = true\n'}),
    (["check-s3-access.py"], "unjustified LIST", {"crates/reader/src/lib.rs": "//! Search.\nfn f(c: &C) { c.list_objects_v2(); }\n"}),
    (["check-budgets.py"], "an enforced row whose test file is missing",
     {"docs/request-budgets.md": "| Objective | Case | Budget | Bound | Status | Gate |\n|---|---|---|---|---|---|\n| `a.requests` | x | 1 | exact | enforced | `crates/reader/tests/b.rs::gate` |\n"}),
    (["check-budgets.py"], "an enforced row whose test is missing",
     {"docs/request-budgets.md": "| Objective | Case | Budget | Bound | Status | Gate |\n|---|---|---|---|---|---|\n| `a.requests` | x | 1 | exact | enforced | `crates/reader/tests/b.rs::gate` |\n",
      "crates/reader/tests/b.rs": "#[test]\nfn other() { check(\"a.requests\", 1, \"\"); }\n"}),
    (["check-budgets.py"], "an enforced row whose test is ignored",
     {"docs/request-budgets.md": "| Objective | Case | Budget | Bound | Status | Gate |\n|---|---|---|---|---|---|\n| `a.requests` | x | 1 | exact | enforced | `crates/reader/tests/b.rs::gate` |\n",
      "crates/reader/tests/b.rs": "#[test]\n#[ignore]\nfn gate() { check(\"a.requests\", 1, \"\"); }\n"}),
    (["check-budgets.py"], "an enforced row whose function is no test",
     {"docs/request-budgets.md": "| Objective | Case | Budget | Bound | Status | Gate |\n|---|---|---|---|---|---|\n| `a.requests` | x | 1 | exact | enforced | `crates/reader/tests/b.rs::gate` |\n",
      "crates/reader/tests/b.rs": "fn gate() { check(\"a.requests\", 1, \"\"); }\n"}),
    (["check-budgets.py"], "an enforced row whose key is outside its test's body",
     {"docs/request-budgets.md": "| Objective | Case | Budget | Bound | Status | Gate |\n|---|---|---|---|---|---|\n| `a.requests` | x | 1 | exact | enforced | `crates/reader/tests/b.rs::gate` |\n",
      "crates/reader/tests/b.rs": "#[test]\nfn gate() { check(\"a.c\", 1, \"\"); }\n// \"a.requests\"\n"}),
    (["check-budgets.py"], "an enforced row whose test module no target declares",
     {"docs/request-budgets.md": "| Objective | Case | Budget | Bound | Status | Gate |\n|---|---|---|---|---|---|\n| `a.requests` | x | 1 | exact | enforced | `crates/reader/tests/it/b.rs::gate` |\n",
      "crates/reader/tests/it/main.rs": "mod other;\n",
      "crates/reader/tests/it/b.rs": "#[test]\nfn gate() { check(\"a.requests\", 1, \"\"); }\n"}),
    (["check-budgets.py"], "an enforced row whose nested test module its parent does not declare",
     {"docs/request-budgets.md": "| Objective | Case | Budget | Bound | Status | Gate |\n|---|---|---|---|---|---|\n| `a.requests` | x | 1 | exact | enforced | `crates/reader/tests/it/leases/b.rs::gate` |\n",
      "crates/reader/tests/it/main.rs": "mod leases;\n",
      "crates/reader/tests/it/leases/mod.rs": "mod other;\n",
      "crates/reader/tests/it/leases/b.rs": "#[test]\nfn gate() { check(\"a.requests\", 1, \"\"); }\n"}),
    (["check-budgets.py"], "an enforced row whose test never names its key",
     {"docs/request-budgets.md": "| Objective | Case | Budget | Bound | Status | Gate |\n|---|---|---|---|---|---|\n| `a.requests` | x | 1 | exact | enforced | `crates/reader/tests/b.rs::gate` |\n",
      "crates/reader/tests/b.rs": "#[test]\nfn gate() { check(\"a.c\", 1, \"\"); }\n"}),
    (["check-budgets.py"], "a blocked row naming no blocker",
     {"docs/request-budgets.md": "| Objective | Case | Budget | Bound | Status | Gate |\n|---|---|---|---|---|---|\n| `a.requests` | x | 0 | exact | blocked |  |\n"}),
    (["check-budgets.py"], "a row with a third status",
     {"docs/request-budgets.md": "| Objective | Case | Budget | Bound | Status | Gate |\n|---|---|---|---|---|---|\n| `a.requests` | x | 0 | exact | aspirational | soon |\n"}),
    (["check-budgets.py"], "an objective ending in no known unit",
     {"docs/request-budgets.md": "| Objective | Case | Budget | Bound | Status | Gate |\n|---|---|---|---|---|---|\n| `a.widgets` | x | 0 | exact | blocked | y |\n"}),
    (["check-budgets.py"], "an objective with no unit segment",
     {"docs/request-budgets.md": "| Objective | Case | Budget | Bound | Status | Gate |\n|---|---|---|---|---|---|\n| `requests` | x | 0 | exact | blocked | y |\n"}),
    (["check-budgets.py"], "an objective twice",
     {"docs/request-budgets.md": "| Objective | Case | Budget | Bound | Status | Gate |\n|---|---|---|---|---|---|\n| `a.requests` | x | 0 | exact | blocked | y |\n| `a.requests` | x | 0 | max | blocked | y |\n"}),
    (["check-rustfs-scope.py"], "a file that reads RUSTFS_BIN and is not listed",
     {"scripts/rustfs-scope.txt": "", "crates/reader/tests/perf.rs": 'fn f() { std::env::var_os("RUSTFS_BIN"); }\n'}),
    (["check-rustfs-scope.py"], "a listed file that no longer reads RUSTFS_BIN",
     {"scripts/rustfs-scope.txt": "crates/reader/tests/perf.rs compat\n", "crates/reader/tests/perf.rs": "fn f() {}\n"}),
    (["check-test-endpoints.py"], "real AWS endpoint", {"crates/reader/src/lib.rs": '//! S.\nconst E: &str = "https://s3.us-east-1.amazonaws.com";\n'}),
    (["check-alloc.py"], "request-path Vec::new without a bound",
     {"crates/reader/src/lib.rs": "//! S.\nfn f() -> Vec<u8> { Vec::new() }\n"}),
    (["check-alloc.py"], "search-crate Vec::new without a bound",
     {"crates/search/src/lib.rs": "//! S.\nfn f() -> Vec<u8> { Vec::new() }\n"}),
    (["check-alloc.py"], "unbounded channel even with a comment",
     {"crates/reader/src/lib.rs": "//! S.\n// ALLOC: fine\nfn f() { let _ = std::sync::mpsc::channel::<u8>(); }\n"}),
    (["check-acked.py"], "an engine sequence read with no reason",
     {"crates/node/src/writer/slot.rs": "//! S.\nfn f(s: &S) -> i64 { s.max_seq_no() }\n"}),
    (["check-arith-allows.py"], "allow without proof",
     {"crates/reader/src/lib.rs": "//! S.\n#[allow(clippy::arithmetic_side_effects)]\nfn f(a: u8) -> u8 { a + 1 }\n"}),
    (["check-test-binaries.py"], "a global allocator in the merged test binary",
     {"crates/reader/tests/it/heap.rs": "//! Heap.\n#[global_allocator]\nstatic A: std::alloc::System = std::alloc::System;\n"}),
    (["check-test-binaries.py"], "a new test file outside the merged binary",
     {"crates/reader/tests/it/main.rs": "mod a;\n", "crates/reader/tests/fresh.rs": "#[test]\nfn t() {}\n"}),
    (["check-test-binaries.py"], "a new directory test target outside the merged binary",
     {"crates/reader/tests/it/main.rs": "mod a;\n", "crates/reader/tests/fresh/main.rs": "mod a;\n", "crates/reader/tests/fresh/a.rs": "#[test]\nfn t() {}\n"}),
    (["check-test-binaries.py"], "a listed test target that merged",
     {"crates/reader/tests/it/main.rs": "mod a;\n", "scripts/test-binaries.txt": "crates/reader/tests/gone.rs  unmerged\n"}),
    (["check-test-binaries.py"], "a listed test target that installs a global allocator",
     {"crates/reader/tests/it/main.rs": "mod a;\n", "scripts/test-binaries.txt": "crates/reader/tests/heap.rs  unmerged\n",
      "crates/reader/tests/heap.rs": "#[global_allocator]\nstatic A: std::alloc::System = std::alloc::System;\n"}),
    (["check-test-binaries.py"], "a listed test target with no known reason",
     {"crates/reader/tests/it/main.rs": "mod a;\n", "scripts/test-binaries.txt": "crates/reader/tests/old.rs  because\n",
      "crates/reader/tests/old.rs": "#[test]\nfn t() {}\n"}),
    (["check-test-binaries.py"], "a test that needs its own process merged into tests/it",
     {"crates/reader/tests/it/main.rs": "mod switch;\n", "crates/reader/tests/it/switch.rs": "//! A switch. Its own test binary: the switch is process-wide.\n#[test]\nfn t() {}\n"}),
    (["check-test-binaries.py"], "proptest seeds left beside a test that moved into tests/it",
     {"crates/reader/tests/it/main.rs": "mod feed;\n", "crates/reader/tests/it/feed.rs": "#[test]\nfn t() {}\n",
      "crates/reader/tests/feed.proptest-regressions": "cc 00\n"}),
    (["check-test-binaries.py"], "proptest seeds for no test",
     {"crates/reader/tests/it/main.rs": "mod a;\n", "crates/reader/tests/it/a.rs": "#[test]\nfn t() {}\n",
      "crates/reader/tests/proptest-regressions/feed.txt": "cc 00\n"}),
    (["check-test-binaries.py"], "a run recipe naming a test target that merged",
     {"crates/reader/tests/it/main.rs": "mod bench;\n", "crates/reader/tests/it/bench.rs": "//! Run: `cargo test -p oss-reader --test bench -- --ignored`.\n#[test]\nfn t() {}\n"}),
    (["check-pack-references.py"], "a new persister of a manifest not in the list",
     {"crates/writer/src/clone.rs": "//! Clone.\nuse oss_format::CommitManifest;\n"}),
    (["check-pack-references.py"], "a listed file that no longer names a manifest or location",
     {"crates/reader/src/shard_files.rs": "//! Files.\n"}),
    (["check-pack-references.py"], "a malformed list row",
     {"docs/pack-reference-sources.tsv": "crates/reader/src/shard_files.rs\tmaybe\t\n"}),
    (["check-register-swaps.py"], "a commit register swapped outside the gate's helper",
     {"crates/writer/src/publish/checkpoint.rs": "//! F.\nfn f(p: &P) { p.register.swap(1, &[]); }\n"}),
    (["check-register-swaps.py"], "a commit register swap split over two lines",
     {"crates/writer/src/publish/checkpoint.rs": "//! F.\nfn f(p: &P) {\n    p.register\n        .swap(1, &[]);\n}\n"}),
    (["check-plugin-registers.py"], "a plugin register read through the blob store",
     {"crates/meta/src/plugin_jobs.rs": "//! J.\nfn f(s: &S) { s.store.read_register(\"k\", &mut []); }\n"}),
    (["check-plugin-registers.py"], "a plugin register read by its full path in a new registry submodule",
     {"crates/meta/src/schedule_registry/more.rs": "//! M.\nfn f(s: &S) { BlobStore::read_register(&*s.store, \"k\", &mut []); }\n"}),
    (["check-plugin-registers.py"], "a listed plugin register file missing from its crate",
     {"crates/meta/src/lib.rs": "//! Meta.\n"}),
    (["check-plugin-registers.py"], "a plugin register swap split over two lines",
     {"crates/meta/src/schedule_registry.rs": "//! R.\nfn f(s: &S) {\n    s.store\n        .swap_register(\"k\", 1, &[]);\n}\n"}),
    (["check-dev-notes.py"], "milestone id in a comment", {"crates/reader/src/lib.rs": "//! S.\n// added in M3\n"}),
    (["check-notifications-no-proxy.py"], "the notifications port naming the plugin proxy",
     {"crates/node/src/notifications_route/mod.rs": "//! S.\nuse crate::plugin_proxy::Proxy;\n"}),
    (["check-released-ports.py"], "a port taken with bind(0) and let go",
     {"crates/node/tests/x.rs": "fn p() -> u16 {\n    std::net::TcpListener::bind(\"127.0.0.1:0\")\n        .unwrap()\n        .local_addr()\n        .unwrap()\n        .port()\n}\n"}),
    (["check-released-ports.py"], "a bound listener dropped to free its port",
     {"crates/node/tests/x.rs": "fn p() -> u16 {\n    let l = std::net::TcpListener::bind(\"127.0.0.1:0\").unwrap();\n    let port = l.local_addr().unwrap().port();\n    drop(l);\n    port\n}\n"}),
    (["check-structured-logs.py"], "a raw eprintln in shipped code",
     {"crates/reader/src/lib.rs": "//! S.\nfn f() {\n    eprintln!(\"oops {}\", 1);\n}\n"}),
    (["check-links.py"], "broken relative link", {"README.md": "See [gone](missing.md).\n"}),
    (["check-unsafe.py"], "crate-wide allow(unsafe_code)", {"crates/reader/src/lib.rs": "//! S.\n#![allow(unsafe_code)]\n"}),
    (["check-unsafe.py"], "item-level warn(unsafe_code)", {"crates/reader/src/lib.rs": "//! S.\n#[warn(unsafe_code)]\nfn f() {}\n"}),
    (["check-unsafe.py"], "unsafe impl Send", {"crates/reader/src/lib.rs": "//! S.\nstruct P;\nunsafe impl Send for P {}\n"}),
    (["check-unsafe.py"], "transmute", {"crates/reader/src/lib.rs": "//! S.\nfn f(x: u32) -> f32 { unsafe { std::mem::transmute(x) } }\n"}),
    (["check-unsafe.py"], "extern block", {"crates/reader/src/lib.rs": '//! S.\nunsafe extern "C" { fn abs(x: i32) -> i32; }\n'}),
    (["check-unsafe.py"], "unsafe_code relaxed in a manifest",
     {"Cargo.toml": '[workspace]\n\n[workspace.lints.rust]\nunsafe_code = "allow"\n'}),
    (["check-invariants.py"], "invariant naming a missing test",
     {"docs/invariants.md": "| Id | Invariant | Evidence |\n|---|---|---|\n| I-1 | ids differ | `no_such_test` |\n"}),
    (["check-invariants.py"], "invariant with no evidence",
     {"docs/invariants.md": "| Id | Invariant | Evidence |\n|---|---|---|\n| I-1 | ids differ | trust me |\n"}),
    (["check-verified.py"], "criterion without evidence",
     {"docs/specs/ids/SPEC.md": "# Ids\n\n## Acceptance criteria\n\n- AC-1: ids differ\n- AC-2: ids sort\n"}),
    (["check-verified.py"], "evidence naming a missing test", {"docs/specs/ids/VERIFIED.md": "- AC-1: `no_such_test`\n"}),
    (["check-port-map.py"], "Rust file without a row", {"crates/types/src/ids.rs": "//! x\n"}),
    (["check-port-map.py"], "port row without its Java source",
     {"crates/reader/port-map.tsv": "rust_path\tkind\tjava_source\tnote\nsrc/lib.rs\tport\t\tquery phase\n"}),
    (["check-crate-layout.py"], "crate without its CLAUDE.md adapter", {"crates/types/CLAUDE.md": None}),
    (["check-harness.py"], "no .claude/skills link", {".claude/skills": None}),
    (["check-harness.py"], "skill name differs from its directory",
     {".agents/skills/demo/SKILL.md": "---\nname: other\ndescription: \"WHAT: A demo. USE WHEN: testing.\"\n---\n\n## Enforced by\n\n- x\n"}),
    (["check-harness.py"], "skill description without USE WHEN",
     {".agents/skills/demo/SKILL.md": "---\nname: demo\ndescription: A demo skill\n---\n\n## Enforced by\n\n- x\n"}),
    (["check-harness.py"], "skill without Enforced by",
     {".agents/skills/demo/SKILL.md": "---\nname: demo\ndescription: \"WHAT: A demo. USE WHEN: testing.\"\n---\n\n# Demo\n"}),
    (["check-harness.py"], "skill over 100 lines",
     {".agents/skills/demo/SKILL.md": "---\nname: demo\ndescription: \"WHAT: A demo. USE WHEN: testing.\"\n---\n\n## Enforced by\n\n- x\n" + "line\n" * 100}),
    (["check-harness.py"], "reference to a missing skill", {"AGENTS.md": "Read the `gone` skill.\n"}),
    (["check-harness.py"], "reference to a missing script", {"AGENTS.md": "Run `scripts/gone.sh`.\n"}),
    (["check-harness.py"], "AGENTS.md over its budget", {"AGENTS.md": "x" * 6000}),
    (["check-harness.py"], "tree check with no mechanical-gates row", {"docs/mechanical-gates.md": ""}),
    (["check-node-settings.py"], "a row for a name nothing reads",
     {"crates/node/src/boot/persisted/node_settings/names.tsv": "OSS_GHOST\tserverless.node.ghost\n"}),
    (["check-node-settings.py"], "a row whose key is outside the node-local names",
     {"crates/node/src/boot/persisted/node_settings/names.tsv": "OSS_STORE\tserverless.search.store\n"}),
    (["check-node-settings.py"], "a name listed twice",
     {"crates/node/src/boot/persisted/node_settings/names.tsv": "OSS_STORE\tserverless.node.store\nOSS_STORE\tserverless.node.store2\n"}),
    (["check-node-settings.py"], "a moved knob given a node setting",
     {"crates/node/src/boot/persisted/node_settings/names.tsv": "OSS_STORE\tserverless.node.store\n",
      "crates/node/src/boot/persisted/moved.rs": 'const A: &str = "OSS_STORE";\n'}),
    (["check-providers.py"], "a seam with no row in docs/providers.md",
     {"crates/node/src/extra.rs": 'const S: Seam<X, dyn T> = Seam::new("extra", "serverless.extra.provider", Scope::ClusterAtStart, "a", &[]);\n'}),
    (["check-providers.py"], "a cluster-at-start seam keyed by an environment name",
     {"crates/node/src/extra.rs": 'const S: Seam<X, dyn T> = Seam::new("extra", "OSS_EXTRA", Scope::ClusterAtStart, "a", &[]);\n',
      "docs/providers.md": "| `extra` | `OSS_EXTRA` | cluster-at-start | a | x |\n"}),
    (["check-providers.py"], "a row naming a seam nothing declares",
     {"docs/providers.md": "| `membership` | `serverless.membership.provider` | cluster-at-start | a | x |\n| `blob_store` | `OSS_STORE` | bootstrap | a | x |\n| `ghost` | `OSS_GHOST` | bootstrap | a | x |\n"}),
    (["check-providers.py"], "a row whose scope differs from its declaration",
     {"docs/providers.md": "| `membership` | `serverless.membership.provider` | bootstrap | a | x |\n| `blob_store` | `OSS_STORE` | bootstrap | a | x |\n"}),
    (["check-extension-pins.py"], "a shipped configuration turning pins on",
     {"deploy/node.yml": "serverless.extensions.pins.allowed: true\n"}),
    (["check-extension-pins.py"], "a shell script turning pins on",
     {"scripts/run.sh": "export X='\"serverless.extensions.pins.allowed\": true'\n"}),
    (["check-analyzer-sites.py"], "a new site building a built-in analyzer",
     {"crates/reader/src/fresh.rs": "let a = Analyzer::standard(None);\n"}),
    (["check-analyzer-sites.py"], "a new search-crate site building a built-in analyzer",
     {"crates/search/src/fresh.rs": "let a = Analyzer::standard(None);\n"}),
    (["check-register-wiring.py"], "a node file building the catalog over the bucket",
     {"crates/node/src/fresh.rs": "let d = DescriptorStore::new(store, base, mode)?;\n"}),
    (["check-register-wiring.py"], "a node file wrapping the bucket's own registers",
     {"crates/node/src/fresh.rs": "#[cfg(test)]\nmod tests {\n}\nlet s = BlobState::new(store);\n"}),
    (["check-register-wiring.py"], "a constructor after an indented test-only item",
     {"crates/node/src/fresh.rs": "impl X {\n    #[cfg(test)]\n    fn h() {}\n    fn real() { ShardHeadStore::new(a) }\n}\n"}),
    (["check-register-wiring.py"], "a register store imported under another name",
     {"crates/node/src/fresh.rs": "use oss_meta::DescriptorStore as Catalog;\n"}),
    (["check-register-wiring.py"], "a node file building a membership over the bucket",
     {"crates/node/src/fresh.rs": "let m = Membership::new(store, base, clock, config)?;\n"}),
    (["check-register-wiring.py"], "the object store's registers named outside boot",
     {"crates/node/src/fresh.rs": "let r = MetaRegisters::default();\n"}),
    (["check-register-wiring.py"], "a stock cluster's registers read outside a release's source",
     {"crates/node/src/fresh.rs": "let c = MetaRegisters::stock_cluster_config(store, base)?;\n"}),
    (["check-register-wiring.py"], "the plugin-state file building the catalog over the bucket",
     {"crates/node/src/cost_stats.rs": "let d = DescriptorStore::new(store, base, mode)?;\n"}),
    (["check-mode-branches.py"], "a shipping file branching on the storage mode",
     {"crates/node/src/fresh.rs": "if oss_format::on_node_disks(&record) {}\n"}),
    (["check-mode-branches.py"], "a shipping file calling the settings-only mode read",
     {"crates/reader/src/fresh.rs": "let e = oss_format::off_hybrid(settings);\n"}),
    (["check-mode-branches.py"], "a shipping file naming the storage mode key's constant",
     {"crates/meta/src/fresh.rs": "let k = oss_format::STORAGE_MODE_KEY;\n"}),
    (["check-mode-branches.py"], "a shipping file naming the storage mode key's text",
     {"crates/node/src/fresh.rs": "let k = \"index.serverless.storage.mode\";\n"}),
    (["check-mode-branches.py"], "an allowed file reading the coordination mode",
     {"crates/node/src/write_log.rs": "fn q() { off_hybrid(s); }\nlet m = \"serverless.node.coordination\";\n"}),
    (["check-mode-branches.py"], "a shipping file comparing with a named engine",
     {"crates/meta/src/fresh.rs": "let ebs = caps == oss_format::EngineCaps::EBS;\n"}),
    (["check-mode-branches.py"], "a shipping file reading the coordination mode",
     {"crates/node/src/fresh.rs": "let m = lookup(\"serverless.node.coordination\");\n"}),
    (["check-mode-branches.py"], "stock-only code outside the profile",
     {"crates/node/src/fresh.rs": "#[cfg(feature = \"stock\")]\nfn join() {}\n"}),
    (["check-mode-branches.py"], "serverless-only code that a stock build leaves out",
     {"crates/node/src/fresh.rs": "#[cfg(not(feature = \"stock\"))]\nfn extra_get() {}\n"}),
    (["check-mode-branches.py"], "an allowed file that no longer reads the mode",
     {"crates/node/src/write_log.rs": "fn quorum() {}\n"}),
    (["check-mode-branches.py"], "the node profile reading the storage mode",
     {"crates/node/src/profile/mod.rs": "let m = \"serverless.node.coordination\";\nlet k = oss_format::STORAGE_MODE_KEY;\n"}),
    (["check-mode-branches.py"], "a node profile that no longer reads the coordination",
     {"crates/node/src/profile/mod.rs": "fn run() {}\n"}),
    (["check-harness.py"], "check script nothing runs", {"scripts/check-orphan.py": ""}),
    (["check-harness.py"], "check script named only in a comment",
     {"scripts/check-orphan.py": "", "scripts/gate.sh": "# check-orphan.py is run elsewhere\n"}),
    (MSG, "Co-Authored-By naming Claude",
     {"msg.txt": "docs(x): explain a thing\n\nCo-Authored-By: Claude <noreply@anthropic.com>\n"}),
    (MSG, "Claude-Session trailer", {"msg.txt": "docs(x): explain a thing\n\nClaude-Session: https://claude.ai/code/session_1\n"}),
    (MSG, "Revert commit carrying Co-Authored-By: Claude",
     {"msg.txt": "Revert \"docs(x): explain\"\n\nCo-Authored-By: Claude <noreply@anthropic.com>\n"}),
    (MSG, "Generated-with footer", {"msg.txt": "docs(x): explain a thing\n\nGenerated with [Claude Code](https://claude.com/claude-code)\n"}),
    (MSG, "subject not in type(scope) form", {"msg.txt": "Explain a thing\n"}),
    (MSG, "fix commit without Spec", {"msg.txt": "fix(x): repair a thing\n"}),
    (MSG_CI, "ci mode still refuses attribution",
     {"msg.txt": "fix(x): repair a thing\n\nCo-Authored-By: Claude <noreply@anthropic.com>\n"}),
    (PR, "PR title not in type(scope) form", {"title.txt": "Explain a thing\n"}),
    (PR, "fix PR without a Spec line", {"title.txt": "fix(x): repair a thing\n"}),
    (PR, "fix PR naming a missing spec",
     {"title.txt": "fix(x): repair a thing\n", "body.md": CLEAN_BODY + "\nSpec: docs/specs/gone/SPEC.md\n"}),
    (PR, "PR body with an attribution footer",
     {"body.md": CLEAN_BODY + "\nGenerated with [Claude Code](https://claude.com/claude-code)\n"}),
    (PR, "PR body with the tool footer pointing at a session",
     {"body.md": CLEAN_BODY + "\n---\n_Generated by [Claude Code](https://claude.ai/code/session_01abc)_\n"}),
    (PR, "PR body with the tool footer and a session link",
     {"body.md": CLEAN_BODY + "\nhttps://claude.ai/code/session_01abc\n\n---\n_Generated by [Claude Code](https://claude.ai/code)_\n"}),
    (PR, "PR body with a session link", {"body.md": CLEAN_BODY + "\nhttps://claude.ai/code/session_01abc\n"}),
    (PR, "PR body ending in the tool-appended Generated-by footer",
     {"body.md": CLEAN_BODY + "\n---\n_Generated by [Claude Code](https://claude.ai/code)_\n"}),
    (PR, "PR body ending in the Generated-with emoji footer",
     {"body.md": CLEAN_BODY + "\n🤖 Generated with [Claude Code](https://claude.com/claude-code)\n"}),
    (PR, "PR body with an attribution header", {"body.md": "<!-- claude-projects-attribution: {} -->\n" + CLEAN_BODY}),
    (PR, "PR body with a Requested-by line", {"body.md": "_Requested by **Huy**_\n" + CLEAN_BODY}),
    (PR, "PR body missing a section", {"body.md": "## Intent\nx\n"}),
    (PR, "new workspace crate without an ADR",
     {"changed.txt": "crates/extra/Cargo.toml\n", "added.txt": "crates/extra/Cargo.toml\n"}),
    (PR, "high-risk path without label or ADR", {"changed.txt": "crates/blob/src/store.rs\n"}),
]

# (argv, description, overrides) that must pass: a rule moved, not dropped.
OK_CASES = [
    (["check-test-binaries.py"], "run recipes naming targets that exist, and a dated record",
     {"crates/reader/tests/it/main.rs": "mod bench;\n", "crates/reader/tests/it/bench.rs": "//! Run: `cargo test -p oss-reader --test it bench:: -- --ignored`.\n#[test]\nfn t() {}\n",
      "crates/reader/tests/solo.rs": "#[global_allocator]\nstatic A: std::alloc::System = std::alloc::System;\n",
      "docs/x.md": "cargo test --test solo\n",
      "docs/specs/x/VERIFIED.md": "ran cargo test --test bench\n"}),
    (["check-test-binaries.py"], "proptest seeds where proptest reads them",
     {"crates/reader/tests/it/main.rs": "mod feed;\nmod emu;\n", "crates/reader/tests/it/feed.rs": "#[test]\nfn t() {}\n",
      "crates/reader/tests/it/emu/mod.rs": "mod reads;\n", "crates/reader/tests/it/emu/reads.rs": "#[test]\nfn t() {}\n",
      "crates/reader/tests/proptest-regressions/feed.txt": "cc 00\n",
      "crates/reader/tests/proptest-regressions/emu/reads.txt": "cc 00\n",
      "crates/reader/tests/solo.rs": "#[global_allocator]\nstatic A: std::alloc::System = std::alloc::System;\n",
      "crates/reader/tests/solo.proptest-regressions": "cc 00\n"}),
    (["check-test-binaries.py"], "a new test file in a crate whose tests are not merged yet",
     {"crates/writer/tests/fresh.rs": "#[test]\nfn t() {}\n"}),
    (["check-test-binaries.py"], "a test target with a global allocator, a listed one, and tests/it",
     {"crates/reader/tests/heap.rs": "#[global_allocator]\nstatic A: std::alloc::System = std::alloc::System;\n",
      "crates/reader/tests/old.rs": "#[test]\nfn t() {}\n",
      "crates/reader/tests/it/main.rs": "mod a;\n",
      "crates/reader/tests/it/a.rs": "#[test]\nfn t() {}\n",
      "crates/reader/tests/support/mod.rs": "pub fn f() {}\n",
      "scripts/test-binaries.txt": "# kept\ncrates/reader/tests/old.rs  unmerged\n"}),
    (["check-budgets.py"], "an enforced row in a module nested two deep in a test target",
     {"docs/request-budgets.md": "| Objective | Case | Budget | Bound | Status | Gate |\n|---|---|---|---|---|---|\n| `a.requests` | x | 1 | exact | enforced | `crates/reader/tests/it/leases/b.rs::gate` |\n",
      "crates/reader/tests/it/main.rs": "mod leases;\n",
      "crates/reader/tests/it/leases/mod.rs": "mod b;\n",
      "crates/reader/tests/it/leases/b.rs": "#[test]\nfn gate() { check(\"a.requests\", 1, \"\"); }\n"}),
    (["check-layering.py"], "oss-node names a stock crate optionally across lines, enabled only by stock",
     {"crates/stock-wire/Cargo.toml": '[package]\nname = "oss-stock-wire"\n\n[lints]\nworkspace = true\n',
      "crates/node/Cargo.toml": '[package]\nname = "oss-node"\n\n[features]\ndefault = ["reader"]\nreader = []\nstock = ["dep:oss-stock-wire"]\n\n[dependencies]\noss-stock-wire = {{\n    workspace = true,\n    optional = true,\n}}\n\n[lints]\nworkspace = true\n'}),
    (["check-layering.py"], "a stock crate on core crates, named optionally by oss-node",
     {"crates/stock-wire/Cargo.toml": '[package]\nname = "oss-stock-wire"\n\n[dependencies]\noss-transport = { workspace = true }\n\n[lints]\nworkspace = true\n',
      "crates/node/Cargo.toml": '[package]\nname = "oss-node"\n\n[dependencies]\noss-stock-wire = { workspace = true, optional = true }\noss-writer = { workspace = true }\n\n[lints]\nworkspace = true\n'}),
    (["check-mode-branches.py"], "the node profile reads the coordination and builds for stock",
     {"crates/node/src/profile/mod.rs": "let m = \"serverless.node.coordination\";\n#[cfg(feature = \"stock\")]\nfn stock() {}\n"}),
    (["check-mode-branches.py"], "the definition, a test file and a comment name the mode",
     {"crates/format/src/storage_mode.rs": "pub const STORAGE_MODE_KEY: &str = \"index.serverless.storage.mode\";\n",
      "crates/node/src/fresh_tests.rs": "assert!(on_node_disks(&r));\n",
      "crates/node/src/fresh.rs": "// on_node_disks( was here\nlet c = oss_format::EngineCaps::of(&r).local_copies;\n"}),
    (["check-register-wiring.py"], "the wiring module and test code build register stores",
     {"crates/node/src/meta_registers.rs": "let d = DescriptorStore::new(store, base, mode)?;\n",
      "crates/node/src/fresh_tests.rs": "let d = DescriptorStore::new(store, base, mode)?;\n",
      "crates/node/src/fresh.rs": "#[cfg(test)]\n#[test]\nfn t() {\n    ClusterConfig::new(s, b);\n}\n"}),
    (["check-register-wiring.py"], "a release's source reads the stock members' registers",
     {"crates/node/src/plugin_proxy/divert/release/source.rs": "let c = MetaRegisters::stock_cluster_config(store, base)?;\n"}),
    (["check-register-wiring.py"], "the plugins' registers wrapped over the bucket",
     {"crates/node/src/cost_stats.rs": "Arc::new(BlobState::new(Arc::clone(store)))\n"}),
    (["check-analyzer-sites.py"], "a listed site and a test file build analyzers",
     {"crates/search/src/fetch/highlight.rs": "let a = Analyzer::keyword();\n",
      "crates/reader/src/fresh_tests.rs": "let a = Analyzer::standard(None);\n"}),
    (["check-extension-pins.py"], "pins left off in a configuration",
     {"deploy/node.yml": "serverless.extensions.pins.allowed: false\n"}),
    (MSG_CI, "ci mode accepts a fix with no Spec and a free-form subject", {"msg.txt": "Repair a thing\n"}),
    (PR, "docs PR title needs no Spec", {}),
    (PR, "fix PR with Spec: none", {"title.txt": "fix(x): repair a thing\n", "body.md": CLEAN_BODY + "\nSpec: none (typo)\n"}),
    (PR, "fix PR naming an existing spec",
     {"title.txt": "fix(x): repair a thing\n", "body.md": CLEAN_BODY + "\nSpec: docs/specs/ids/SPEC.md\n"}),
]


def fixture_env(**extra):
    # Hooks export repository paths. A temporary fixture must never inherit them.
    return {key: value for key, value in os.environ.items() if not key.startswith("GIT_")} | extra


def build(tmp, overrides):
    files = dict(CLEAN)
    files.update(overrides)
    for rel, text in files.items():
        if text is None:
            continue
        path = tmp / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8", newline="\n")
    subprocess.run(["git", "init", "-q"], cwd=tmp, env=fixture_env(), check=True)


def run(tmp, argv):
    env = fixture_env(CHECK_ROOT=str(tmp))
    # shutil.which searches PATH, so Windows finds Git Bash, not the WSL launcher.
    runner = [shutil.which("bash") or "bash"] if argv[0].endswith(".sh") else [sys.executable]
    args = runner + [str(HERE / argv[0])] + [str(tmp / a) if a.endswith((".md", ".txt")) else a for a in argv[1:]]
    return subprocess.run(args, cwd=tmp, env=env, capture_output=True, text=True).returncode


def main():
    failures = []
    # These fixtures plant missing inputs and command failures in the edit runner
    # and timed gate, without running a Rust build or the full gate recursively.
    feedback = subprocess.run([sys.executable, str(HERE / "dev-feedback-test.py")],
                              env=fixture_env(), capture_output=True, text=True)
    if feedback.returncode:
        failures.append(f"dev-feedback-test.py: {feedback.stdout}{feedback.stderr}")
    slow = subprocess.run([sys.executable, str(HERE / "slow-tests-test.py")],
                          env=fixture_env(), capture_output=True, text=True)
    if slow.returncode:
        failures.append(f"slow-tests-test.py: {slow.stdout}{slow.stderr}")
    checks = sorted({c[0][0] for c in CASES})
    with tempfile.TemporaryDirectory() as d:
        tmp = pathlib.Path(d)
        build(tmp, {})
        for check in checks:
            argv = {"check-pr.py": PR, "check-commit-msg.sh": MSG, "coverage-floors.py": FLOORS}.get(check, [check])
            if run(tmp, argv) != 0:
                failures.append(f"{check}: fails on the clean tree")
    for argv, desc, overrides in CASES:
        with tempfile.TemporaryDirectory() as d:
            tmp = pathlib.Path(d)
            build(tmp, overrides)
            if run(tmp, argv) == 0:
                failures.append(f"{argv[0]}: passed on planted violation: {desc}")
    for argv, desc, overrides in OK_CASES:
        with tempfile.TemporaryDirectory() as d:
            tmp = pathlib.Path(d)
            build(tmp, overrides)
            if run(tmp, argv) != 0:
                failures.append(f"{argv[0]}: failed a case that must pass: {desc}")
    if failures:
        print("\n".join(failures))
        print(f"selftest-checks: {len(failures)} problem(s)")
        return 1
    print(f"selftest-checks: ok ({len(checks)} checks pass clean, {len(CASES)} planted violations caught, {len(OK_CASES)} allowed cases pass)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
