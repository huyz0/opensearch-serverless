# Composition spine (stock-cluster mode, phase 0)

## Serves

Phase 0 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md): engines and the node's coordination are chosen in one place before a third engine (`stock`) is added. Serverless behaviour does not change.

## Change

Phase 0 lands in slices, each behaviour-neutral for serverless.

**Slice 1 (AC-1 to AC-5).**
- `oss_format::EngineCaps` answers what an index's engine can and must do. It is resolved from the record or the settings in `crates/format/src/storage_mode.rs`, and nowhere else. Its fields: segments in the bucket, local copies, copies are durability, always on the quorum log, joins buckets.
- `on_node_disks` and `off_hybrid` become private to that file. Every shipping caller in `oss-meta`, `oss-reader`, `oss-replication` and `oss-node` asks for the capability it depends on instead.
- The tree check `check-mode-branches.py` refuses a new storage-mode or coordination-mode read outside its allowed files. Those files are the definition, the create-time validation, and the descriptor decoding and write-log choice over parsed settings. Each allowed file must still match, so the list only shrinks.

**Slice 2 (AC-6).**
- The writer's `IndexInfo` carries the engine's `EngineCaps` in place of its `on_disks` flag. Its `ebs` flag, which meant "writes on the quorum log", is named `quorum_logged`.
- The write-log choice and the copy gate keep their own parse of the storage mode beside the caps. That parse is a fail-closed guard: two reviews found settings shapes (an empty object under the key, a repeated key) that it reads as off `hybrid` and the flat reading in `oss_format` reads as `hybrid`. Retiring it would change those answers, so it waits for a decision of its own, and `descriptor_routes.rs` and `write_log.rs` stay on the check's allowed list.

**Next** (its own spec): the `IndexEngine` trait and registry in `crates/node/src/engine/`, and the node profile, built with the stock provider of phase 1, its second implementation.

Not changed:
- Any request, response, setting, default or request count.
- The create-time validation of `index.serverless.storage.mode`.
- The `ebs` modules' own logic.

## Acceptance criteria

- AC-1: an index record or its settings resolve to the `hybrid` or `ebs` caps exactly as `on_node_disks` and `off_hybrid` resolved them, damaged settings included.
- AC-2: no shipping file outside the check's allowed list calls `on_node_disks(` or `off_hybrid(`, names `STORAGE_MODE_KEY` or `STORAGE_MODE`, or compares with `EngineCaps::HYBRID`/`EBS`. `check-mode-branches.py` passes on the tree, and fails on each planted violation in `selftest-checks.py`.
- AC-3: the existing tests of every crate a slice touches pass with no assertion edited (test diffs only rename the two `IndexInfo` fields in literals). Slice 1 touches `oss-format`, `oss-meta`, `oss-reader`, `oss-replication` and `oss-node`; slice 2 touches `oss-writer` and `oss-node`.
- AC-4: the request-count rows of `docs/request-budgets.md` are unchanged, and `check-budgets.py` passes.
- AC-5: a serverless node's cluster answers stay pinned by the existing exact-body tests, whose files this change leaves unedited (`git diff --stat origin/main` names none of them): `crates/node/tests/it/cluster_state.rs`, `crates/node/tests/it/cluster_routes.rs` and `crates/node/tests/it/nodes_routes.rs`.

- AC-6: the writer's `IndexInfo` has no `ebs` or `on_disks` field; it has `quorum_logged` and `caps`.

## Test plan

- AC-1: `the_caps_follow_the_record_and_the_settings_alone` beside the existing `the_mode_or_the_format_says_an_index_is_on_node_disks`. A swapped field in `HYBRID` or `EBS` fails the first.
- AC-2: the tree check and its planted cases: a call, a named engine, the coordination literal, `cfg(feature = "stock")`, and an allowed file that no longer matches. Each must fail, and a test file, a comment and the definition must pass.
- AC-3 to AC-6: the existing suites and the compiler, with no new test needed. A mis-mapped capability shows there as a refused PIT, snapshot, clone, follower or restore on the wrong engine, a wrong copy gate, or a wrong health colour.

## S3 request budget

Unchanged. The caps are computed from bytes already read; no slice adds a read.

## Switch

None. Phase 0 is a refactor with no downside, so it needs no switch (principles: no downside, no switch).

## Risks

- **A wrong capability at one site.** Today every capability equals "on node disks", so a mis-mapping cannot change a result until a third engine exists. The risk is naming: a site that asks the wrong question would behave wrongly for `stock`. Review checks each site's question.
- **The reader's settings-only read.** It stays settings-only, as before, and so ignores the record's format.
- **Two sources for quorum logging.** `quorum_logged` reads the settings alone, while `caps` reads the record, whose `ebs` format alone also sets `caps.quorum_log`. That was already so before slice 2. A record marked only by the format therefore has `caps.quorum_log` true and `quorum_logged` false. Aligning them changes behaviour, so it is left for its own change.
- **Interim readers of the caps.** ADR 0218 wants `EngineCaps` read only by the engines and at refusals. Health, drain, the opener, the descriptor decoding and the reader still read it here; the engine registry slice moves them behind `IndexEngine`. Until then a `stock` index must not reach the reader or `IndexInfo`'s `on_disks` paths, which ask `segments_in_bucket` or `local_copies` and would find neither.
