# An index's own merge policy (`index.merge.policy.*`)

## Serves

Compatibility with stock clients and templates that set an index's merge policy (the compatibility goal in [docs/compatibility.md](../../compatibility.md)), and a per-index merge override that [writer-segment-merge](../writer-segment-merge/SPEC.md) left as a follow-up. Ported from the EBS branch (35811ad4), where two design reviews and a tie-break chose it (option M2 (b) of that branch's merge spec). Not tied to a storage mode.

## Change

Before, a create or settings update naming `index.merge.policy.*` was refused 501, and every shard merged with the node's `serverless.writer.merge.*` settings.

- A create or a settings update takes stock's `index.merge.policy.segments_per_tier`, `max_merge_at_once`, `max_merged_segment`, `floor_segment`, `deletes_pct_allowed` and `expunge_deletes_allowed`, checked with stock's bounds and messages (a value stock refuses answers 400) and stored as given (`crates/node/src/writer/merging/policy.rs`; byte sizes parsed as stock's `ByteSizeValue` in `policy/byte_size.rs`).
- The descriptor read (`descriptor_routes`) gives `IndexInfo::merge` (`IndexMergePolicy`) from the first three, flat or nested, string or number.
- The writer resolves a shard's merge settings at each merge from the index cache (`writer::merging::resolved` through `MergeSource`), so an update reaches an open shard at its next merge with no request. Each value set takes the place of the node's, held to the node settings' bounds (at most 64 tiers and 64 segments a merge); `max_merged_segment` is also held to the node's configured cap, so an index can lower it but never raise it (a merge reserves twice its cap from the node's pool, which the operator sizes by the node setting; stock's 5gb default merges at the node's cap). While the index cache does not hold the index (the cache off, or an entry just invalidated) a merge uses the node's settings.
- `floor_segment`, `deletes_pct_allowed` and `expunge_deletes_allowed` are checked and stored, not read (the engine's 16 MiB floor stays).

Not changed: an index without these keys merges as before; the node settings; requests.

## Acceptance criteria

- AC-1: the merge policy keys are checked at create and on update with stock's bounds (a refused value answers 400 with stock's message), read back as given, and an update reaches a shard already open at its next merge; a value past the node's bound merges at the bound, and a merged-segment cap above the node's merges at the node's; an index without them merges as before; the three unread keys change nothing; no request is added.

## Test plan

- AC-1: `crates/node/src/writer/merging/policy/tests.rs`, `an_indexs_merge_policy_is_read_flat_or_nested` in `crates/node/src/descriptor_routes_tests.rs`, the clamp in `crates/node/src/writer/merging.rs`, the byte sizes in `crates/node/src/writer/merging/policy/byte_size.rs`, and booted in `crates/node/tests/it/writer_merge_index_policy.rs`; no request added: `crates/node/tests/it/writer_merge_budget.rs` (`write.merge.requests` exact).

## S3 request budget

None added per merge: the policy is read from the descriptor the writer's index cache already holds. An index that sets more tiers than the node keeps more segments a commit, so a cold reader of it makes more ranged GETs; that is the index owner's choice, as in stock.

## Switch

None: an index that does not set the keys behaves as before, and one that sets them asked for it. A refused 501 becomes accepted, which only widens what stock clients can send.

## Risks

- A fractional `segments_per_tier` merges as its whole part, and `NaN` is refused where stock takes it.
- Two reviews (both "merge after fixes"): an index could raise the merge memory cap up to 1 GiB past the operator's setting (fixed: it can only lower it); merge-key checks with `accepts` broke the writer-only test build (fixed); `inf`/`nan` spellings Java refuses and `1.5b` were taken (fixed); the cache-miss fallback was undocumented (now in Change and compatibility).
- `max_merged_segment` of `-1`, or `floor_segment` of `0` or `-1`, is refused at once with Lucene's message, where stock fails later when it builds the policy.
