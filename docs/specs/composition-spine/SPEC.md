# Composition spine (stock-cluster mode, phase 0)

## Serves

Phase 0 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md): engines and the node's coordination are chosen in one place before a third engine (`stock`) is added. Serverless behaviour does not change.

## Change

Phase 0 lands in slices, each behaviour-neutral for serverless. This spec is the first.

**Slice 1 (this spec).**
- `oss_format::EngineCaps` answers what an index's engine can and must do. It is resolved from the record or the settings in `crates/format/src/storage_mode.rs`, and nowhere else. Its fields: segments in the bucket, local copies, copies are durability, always on the quorum log, joins buckets.
- `on_node_disks` and `off_hybrid` become private to that file. Every shipping caller in `oss-meta`, `oss-reader`, `oss-replication` and `oss-node` asks for the capability it depends on instead.
- The tree check `check-mode-branches.py` refuses a new storage-mode or coordination-mode read outside its allowed files. Those files are the definition, the create-time validation, and the descriptor decoding and write-log choice over parsed settings. Each allowed file must still match, so the list only shrinks.

**Next slices** (their own specs): `IndexInfo` carries `EngineCaps` in place of its `ebs` and `on_disks` booleans; `crates/node/src/engine/` holds the `IndexEngine` trait and registry, starting with the write-log choice; `copy_gate` and `quorum_logged` drop their parsed-settings `off_hybrid`, and `descriptor_routes.rs` and `write_log.rs` leave the allowed list.

Not changed:
- Any request, response, setting, default or request count.
- The create-time validation of `index.serverless.storage.mode`.
- The `ebs` modules' own logic.

## Acceptance criteria

- AC-1: an index record or its settings resolve to the `hybrid` or `ebs` caps exactly as `on_node_disks` and `off_hybrid` resolved them, damaged settings included.
- AC-2: no shipping file outside the check's allowed list calls `on_node_disks(` or `off_hybrid(`, names `STORAGE_MODE_KEY` or `STORAGE_MODE`, or compares with `EngineCaps::HYBRID`/`EBS`. `check-mode-branches.py` passes on the tree, and fails on each planted violation in `selftest-checks.py`.
- AC-3: the existing tests of every crate slice 1 touches pass with no assertion edited. Those crates are `oss-format`, `oss-meta`, `oss-reader`, `oss-replication` and `oss-node`.
- AC-4: the request-count rows of `docs/request-budgets.md` are unchanged, and `check-budgets.py` passes.
- AC-5: a serverless node's cluster answers stay pinned by the existing exact-body tests, whose files this change leaves unedited (`git diff --stat origin/main` names none of them): `crates/node/tests/cluster_state.rs`, `crates/node/tests/cluster_routes.rs` and `crates/node/tests/nodes_routes.rs`.

## Test plan

- AC-1: `the_caps_follow_the_record_and_the_settings_alone` beside the existing `the_mode_or_the_format_says_an_index_is_on_node_disks`. A swapped field in `HYBRID` or `EBS` fails the first.
- AC-2: the tree check and its planted cases: a call, a named engine, the coordination literal, `cfg(feature = "stock")`, and an allowed file that no longer matches. Each must fail, and a test file, a comment and the definition must pass.
- AC-3 to AC-5: the existing suites, with no new test needed. A mis-mapped capability shows there as a refused PIT, snapshot, clone, follower or restore on the wrong engine, a wrong copy gate, or a wrong health colour.

## S3 request budget

Unchanged. The caps are computed from bytes already read; no slice adds a read.

## Switch

None. Phase 0 is a refactor with no downside, so it needs no switch (principles: no downside, no switch).

## Risks

- **A wrong capability at one site.** Today every capability equals "on node disks", so a mis-mapping cannot change a result until a third engine exists. The risk is naming: a site that asks the wrong question would behave wrongly for `stock`. Review checks each site's question.
- **The reader's settings-only read.** It stays settings-only, as before, and so ignores the record's format.
- **Interim readers of the caps.** ADR 0218 wants `EngineCaps` read only by the engines and at refusals. Health, drain, the opener, the descriptor decoding and the reader still read it here; the engine registry slice moves them behind `IndexEngine`. Until then a `stock` index must not reach the reader or `IndexInfo`'s `on_disks` paths, which ask `segments_in_bucket` or `local_copies` and would find neither.
