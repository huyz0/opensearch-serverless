# Verified: EBS plugin state

- AC-1: MET: `crates/meta/tests/descriptors/ambiguous_swaps.rs`.
  - A document put whose swap applied but answered `Unavailable` keeps its bytes.
  - A document create, a fenced put (`put_if_unchanged`), an update and a monitor create, each of whose swap applied but answered `Conflict(None)`, find their own swap landed and are done. The update's rebuild runs once.
  - A monitor put whose swap applied but answered `Unavailable` is stored and its tenant registered.
  - A monitor put whose create failed unapplied drops its body after one index read.
  - The first keep-the-bytes tests were seen failing before the fix with `MissingContent`. Plants caught each landed check (put, fenced, update, monitor read, monitor error path), an `Err` counted as definite, a refusal dropping without the marker check, and an error path skipping the read.
  - `crates/meta/tests/descriptors/doc_sets.rs` keeps its exact counts, with the one settling read added on the two failure paths.
- AC-2: NOT-RUN: built in PS-ii to PS-v.
- AC-3: NOT-RUN: built in PS-ii to PS-v.
- AC-4: NOT-RUN: built in PS-ii to PS-v.
- AC-5: NOT-RUN: built in PS-ii.
- AC-6: NOT-RUN: built in PS-ii.
- AC-7: NOT-RUN: built in PS-iii.
- AC-8: NOT-RUN: built in PS-iv.
- AC-9: NOT-RUN: built in PS-v.
- AC-10: MET: the condition is recorded in `docs/specs/ebs-plugin-state/SPEC.md` (Decision, P5) and in the EBS plan's item 11 entry; its test is NOT-RUN: it comes with the O3-lift slice.
