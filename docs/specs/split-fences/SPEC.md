# Split fences: what every node keeps while units split

## Serves

[ADR 0110](../../adr/0110-adaptive-shards-split-online-from-the-published-commit.md) slice 3, first part, as its amendment fixes: the fences every node needs before any Rust node retires a unit, so that the split mover (next part) can switch a layout safely. Builds on [shard-modes](../shard-modes/SPEC.md) and [unit-split-build](../unit-split-build/SPEC.md).

## Change

- **Searches plan from the live layout.** A search plans each index from its descriptor, or from its open shard 0. For a moded index an open unit 0 holds the layout it was opened with, which a split later changes and which may retire unit 0 itself. `SearchService` takes a `LayoutSource`; the node installs its descriptor routes, which read the descriptor through the change-stripe-confirmed index cache writers already use, and a plan that took a moded index's shape from an open unit 0 takes the layout from that source. An index without a mode, or one the source cannot answer for (an alias, a restore under way), plans as before.
- **A layout swap moves the shard count.** A descriptor swap of the layout writes `number_of_shards` as the layout's slots (`next_unit_id`), as the Java does, so a reader opens a half with the shard-range check it already makes.
- **A retired unit is not opened.** A writer refuses to open a unit its index's layout neither holds live nor reserves for a pending split's halves, before any head is taken: the write was routed by a stale layout.
- **The layout is read again once the head is won.** The first read happens before the head claim, and a split may switch in between (the splitter held the head until then). A writer of a moded index re-reads the descriptor after the claim: a unit no longer openable refuses the open, and a pending split that would retire the unit is dropped by descriptor compare-and-swap (`without_pending`, the reserved ids stay used) before a write is served. A splitter that lost the unit then fails its switch instead of retiring the unit over writes it never saw.

## Acceptance criteria

- AC-1: an adaptive index whose unit 0 was split (halves built by `oss_writer::split::build`, the layout switched by a descriptor swap) and whose unit 0 commit was then deleted answers `_count` with every document and `_shards.total` 2, and its hits come from the halves only, on a node that had unit 0 open before the switch.
- AC-2: an adaptive index whose layout records a pending split of unit 0: the first write opens unit 0 and, before it is answered, the layout's pending split is gone, its units unchanged and `next_unit_id` still past the reserved ids.
- AC-3: `openable` accepts live units and a pending split's halves, and refuses the retired parent and an id never given; `fence` refuses a writer open of the retired parent and passes a half and an index without a mode.
- AC-4: once the head is won, the layout is read again: a split switched since the open's first read refuses the open, and a pending split of the unit is dropped with exactly 1 GET and 1 PUT; with nothing pending the re-read is 1 GET and no PUT.
- AC-5: with the layout cached, 20 searches of the split index make fewer than 10 reads in all (no descriptor read per search).

## Test plan

- AC-1, AC-2, AC-5: `crates/node/tests/it/shard_modes.rs`, one real node over the emulated S3 front end, the split and the swaps made by a process outside it through the same store.
- AC-3, AC-4: unit tests in `crates/node/src/writer/split/mod.rs`, the counts from the emulator's meter.

## S3 request budget

| Operation | Requests |
|---|---|
| plan a search of a moded index whose unit 0 is open here | 0 on a cache hit; on a miss the descriptor's 1 GET, and at most one stripe GET per window per stripe (the writers' index cache). Was: 0, with the layout unit 0 opened with |
| plan a search of a moded index not open here | unchanged: the descriptor's 1 GET the plan already makes |
| open a unit (writer) of a moded index | +1 descriptor GET after the head claim; +1 conditional PUT when it drops a pending split. Opens scale with nodes and shards, not documents. An index without a mode: unchanged |
| plan a search with the index cache off (`serverless.index_cache.confirm_millis` set to 0), a restore under way, or the stripe unreadable | 1 descriptor GET per search of a moded index whose unit 0 is open here, as every writer's index lookup costs in that mode |

## Switch

None: no index without a mode changes, and a moded index without a split plans and opens exactly as before.

## Risks

- A search may plan from a layout up to one window old after a switch; it then reads the retired parent's last commit, which the janitor keeps until a takeover bumps its term. The mover (next part) keeps the parent for longer than a window.
- A Java node taking the parent does not drop a pending split: in a mixed fleet the race the drop fences stays open until the Java changes (ADR 0110 amendment).
