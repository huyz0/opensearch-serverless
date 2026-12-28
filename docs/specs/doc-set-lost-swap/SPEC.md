# A lost swap answer never deletes named content

## Serves

The invariant that a marker never names a deleted blob, for document sets (templates, pipelines, scripts, plugin documents) and monitors. Ported from the EBS branch (db4c60a0); the bug is the same on S3.

## Change

A document set or a tenant's monitors are content blobs named by one register (the marker, or the monitor index), changed by compare-and-swap. A swap that answers an error (a lost response, a timeout), or a conflict that says no generation (`Conflict(None)`, a retry of a write that applied), may have applied. Before this change:

- `DocSet::put`, `put_if_unchanged` and `update` deleted the new content blob on such an answer, so the marker could name a deleted blob (reads then fail with `MissingContent`).
- A put retried after a `Conflict(None)` read a marker naming its own content: a create (`require_absent`) refused itself as `AlreadyExists` and deleted the blob it had just named; an update rebuilt twice.
- `Monitors::put` likewise refused or failed a put whose index swap had landed, leaving the monitor stored but not registered.

Now:

- `DocSet::swap_outcome` tells `Applied`, `Refused` (a conflict with a generation) and `Unknown` (`Conflict(None)`) apart (`doc_set/unnamed.rs`).
- A change remembers the bytes it wrote (`Unnamed`). After an `Unknown` or an `Err` it deletes them only once a marker read shows them unnamed (`settle`, `drop_unless_named`); a failed read keeps them (storage only: an unnamed blob is never read).
- A change whose next read finds its own bytes named is done: a create returns `Ok`, an update does not rebuild again, a fenced put returns `true`, a monitor put is stored and registered.
- `put`, `put_counted` and `put_capped` move to `doc_set/put.rs`.

Not changed: the formats, a change whose swap applied or was definitely refused, and deletes (`DocSet::delete`, `Monitors::delete` still read an unknown swap as lost; follow-up). A doc-set change whose swap applied and answered an error still answers the error, with its bytes kept; a monitor put re-reads the index and answers `Stored`. A landed doc-set put answers the marker's version as read, which may count later changes of other names.

## Acceptance criteria

- AC-1: a document put whose swap applied and answered an error leaves the document readable.
- AC-2: a document create, a fenced put and an update whose swap applied and answered `Conflict(None)` are done once: no `AlreadyExists`, one rebuild.
- AC-3: a monitor put whose swap applied and answered an error or `Conflict(None)` is stored and its tenant registered.
- AC-4: a change whose swap failed before it applied still deletes its bytes, after one marker read.
- AC-5: a landed put that replaced a document answers `replaced`; a fenced put whose swap applied and answered an error keeps its content.

## Test plan

`crates/meta/tests/it/descriptors/ambiguous_swaps.rs` with the probe store's `LoseSwap` and `LoseSwapAsConflict` quirks (apply, then answer an error or `Conflict(None)`). Removing the "landed" check in `put.rs` fails `a_document_create_that_finds_its_own_swap_landed_is_done`.

## S3 request budget

A change whose swap applied: unchanged. After a swap that failed or answered `Conflict(None)`, one more marker (or monitor index) GET before deleting bytes. On S3 the tagged store answers every 412 as `Conflict(None)`, so every doc-set put, fenced put or update that ends `Contended` pays one GET more (`a_put_that_loses_every_attempt_leaves_no_bytes_behind`: 10 to 11 GETs), as does one whose marker write fails (`a_put_whose_marker_write_fails_drops_the_bytes_it_wrote`: 1 to 2), and a monitor put that ends in an error after an unknown swap. The bytes are still written once per change.

## Switch

None: a correctness fix; its only cost is one GET on a failure path.

## Risks

- **Residual deleted-blob path, kept for cost.** After an unknown swap that is not seen landed, a retry reuses its bytes. If that swap had in fact applied and another writer then replaced or deleted the name, that writer deletes the bytes, and the retry names a deleted blob (reads answer `MissingContent`). It needs a lost answer and a second writer of the same name in that window. Writing fresh bytes on each retry closes it, but on S3 every contended retry would then cost a PUT and a DELETE more (measured on the contention test: 1 PUT and 1 DELETE become 10 each), so that form is not taken. Planned follow-up, cheaper: reuse the bytes only when the marker read after the unknown swap is exactly one generation past the swap's expected one (one swap since, not ours, so ours never named the bytes), and write fresh bytes otherwise; that costs a PUT only on contention deeper than one writer.
- **A swap still in flight.** After an `Err` such as a timeout, the store may still apply the swap after the settle read; the settle then deletes bytes the marker names a moment later. Before this change the delete was immediate.
- **Storage leaks only.** A failed settle read keeps the bytes. A doc-set put, fenced put or update that finds its own swap landed does not drop the bytes that swap replaced (a monitor put does). An error raised before any request (a marker that does not encode) pays the settle GET too. An unnamed blob is never read.
- Content ids are random (128 bits), so no other writer's change can look like this change's landed swap.
