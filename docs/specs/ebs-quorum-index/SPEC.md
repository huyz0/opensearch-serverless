# Quorum write log: entries without the running index

Status: decided 2026-12-09 after two design reviews (see Design reviews). Q1, Q2 and Q3 built (AC-2 partial: the property test is not run, see VERIFIED). Fixes two findings of [ebs-quorum-measure](../ebs-quorum-measure/RESULTS.md) ("Finding: entry headers grow with the unpublished span"). Creating an `ebs` index still answers 501; nothing has shipped, so no quorum log written by an older build exists outside tests.

## Problem

1. Each quorum entry is a node-log blob (`oss_format::node_log::encode`) whose header carries the running index: for every shard with unpublished records, every run of ordinals holding them since the trim point (`with_ordinal` starts a run at every gap). The committer clones its `unpublished` map into each window's encode. So the header grows with every unpublished entry and bytes grow with the square of the span: 40,000 records unpublished made 612 MB a replica (74.6 KB an entry for about 1 KB of records). Even with a publish every second, a shard in every other entry at about 500 entries a second carries about 100 runs, several KB an entry. On a publish stall the bytes, and the takeover's reads, grow without bound. ADR 0901 ("Per-shard index") sends "the window header's running index, once per frame": the design, not only the build, has this cost.
2. The takeover reader keeps reading from the replica that served last (`served`), and past half of `MAX_KEPT` it reads one entry at a time (and `keep` empties the whole cache on overflow). With one survivor answering around 50 ms, replay took 400 s at 40,000 records.

The S3 log shares the format with the Java shell and is not changed.

## Decisions

### I1. Quorum entries are format version 3, with no running index

A v3 entry is a node-log blob whose header has no running-index section: its slices already name its shards. The quorum committer encodes v3 and stops cloning `unpublished` into each window (the map stays for trims, publish and `positions`). Decoding: today's v2 path (the S3 log, and any older reader) refuses v3, so an older reader fails closed; the quorum reader accepts only v3 and refuses v2. Header bytes depend only on the entry's own batches.

### I2. The reader derives the index at fence

`Fenced` gains one index per closed epoch: built from entry `L`'s header for the S3 log (unchanged), derived for a quorum log. For a quorum epoch the reader reads every entry's header from `L`'s trim point to `L` (the trim point never decreases and replicas trim only at or below what the writer sent, so this covers every unpublished run), and builds each shard's runs from the slices. A replica answering `Trimmed{trim}` proves everything below `trim` published: the scan jumps to it (a replica trims only at or below what the writer sent, and `L` carries the writer's latest trim, so within the span this is defensive); an epoch forgotten since the fence ends its scan. A missing entry fails the fence, never skipped. Every user of `ordinals_of` / `header.index` (`max_seq_no_of`, `holds`, `records_from`, `named`, `named_within`) reads the fence's index; commit keys stay included for `read_logged` and filtered out of `named`. The index misses nothing that landed and names nothing that did not (unknown-outcome entries past `L` are absent; resent and recovered entries carry the same bytes). It may name shards whose records in the span are already published (see Risks): runs, not unpublished runs.

As built (Q1): the derived index is set as entry `L`'s header index in `Fenced.last_headers`, so every user reads it unchanged. It is derived at fence, not lazily: a quorum log's reads of known runs (`for_each_record_in*`) come only from splits, which refuse `ebs` shards, so no production path reads known runs of a quorum log without a fence.

Memory: the derived index holds at most one run an entry and shard in the span, bounded by `QuorumSource::with_max_runs` (default 2^20); past it the fence fails closed, never truncates. Until Q2 the scan reads whole entries through the reader's read-ahead, dropping each entry once passed (so it keeps one read's worth, never reaching the one-entry reads past half of `MAX_KEPT`), and the fence keeps no entries when it ends, whatever its outcome: a reader kept between takes (the janitor's, the dead-log pass's) holds only the index. The first take reads its entries again. The janitor's cap (`named_within(cap)`, proactive pass), on header bytes, counts every header the scan reads (`L`'s included), refused the same way (`HeaderTooLarge`), and `Fenced.scanned` keeps that count so a fence already held answers a capped caller the same.

Format rule: quorum entries are read and written only by this crate's quorum log; the Java shell logs to S3 and never reads them, so v3 needs no Java change, and its decoder is tested on Rust-written bytes (truncated and corrupt cases included). ADR 0901 records the format and that exemption from the format crate's rules (I5, moved into Q1).

### I3. A headers-only read

The replica's read gains a mode answering each entry's 9-byte prefix and header only (the header length is in the prefix; the replica needs no other format knowledge; journal and snapshots unchanged). Transport carries the flag; an older replica (none shipped) refuses the unknown flag and the reader falls back to whole entries. The fence scan uses it, so a fence reads about the span's header bytes, and each take reads only its shard's entries.

As built (Q2): the flag is a trailing boolean of the read request, written only when set, so whole-entry reads (recovery, catch-up, takes) cross builds unchanged. A replica built before it refuses a headers read (bytes left over) and the reader treats that as any failed replica, with no fallback: nothing has shipped, and every replica of a fleet runs this build. The replica reads each entry whole into one scratch buffer (at most a frame, reserved with the answer in the transport handler), checks its CRC, and answers the bytes up to its header's end; an entry too short for the prefix, or whose length is negative or past the entry, is answered whole. `max_bytes` counts the bytes answered, at most `MAX_READ_ENTRIES` entries a read, and the whole entries read from disk stop at `MAX_READ_BYTES` (or the first entry alone), as a whole read's do, so a headers read costs a replica no more disk work or pinned time than a whole one; a span past that takes several reads. The fence reads `L`'s header and the span's headers this way; the scan keeps none of them. Takes still read whole entries from the wanted one to `L` (the read-ahead): reading only the shard's entries needs run-sized reads, which come with I4 (Q3), so AC-5's peer-byte bound for takes moves to Q3.

### I4. Reader replica choice and read size

Replicas are ordered by a decaying mean of measured read latency, keyed by node id across epochs; an unmeasured replica is asked first only when none is measured. Every per-replica check stays (incarnation, `NotSealed` then seal, lacks, trimmed, failure to the next). Near `MAX_KEPT` the reader asks from the wanted entry to the end of the shard's current run (bounded by the read limits), not one entry at a time.

As built (Q3), two deviations, both for fewer round trips:

- An unmeasured replica is asked before measured ones (a decaying mean, a quarter of each new sample; a refused or unanswered read counts as 10 s, a replica lacking the entry counts nothing). Asking it only when none is measured would leave a slow replica that served first serving forever, the finding this fixes; measuring each node once costs at most one read a node, kept across epochs. So that one failure does not leave a fast replica behind a slow one for good, each other replica in turn is asked first every 64 orders, and a sample under a quarter of the mean replaces it.
- A take's whole-entry reads ask from the wanted entry to the end of its run, extended through the shard's next runs while each gap is at most 16 entries, bounded by the read limits; the one-entry reads near `MAX_KEPT` are gone (past it the kept entries are dropped and reading goes on). A short gap's bytes (about 1.5 KB an entry) cost less than a cross-AZ round trip; a long gap's do not. So shards written apart, and sparse shards, read about their own entries (AC-5); shards interleaved closely through the span each read most of it: bytes for round trips, peer bytes and no S3 request. Decided by the two Q3 code reviews, which both asked for the gap bound over reading to the shard's last entry. The hint lives on the reader, so takes sharing a reader may size each other's reads, never change what they read.

### I5. ADR 0901

A correction banner on "Per-shard index" (the replica keeps nothing per shard; the reader derives it from headers, read headers-only) and its cross-AZ cost note, after an independent review.

## Acceptance criteria

- AC-1: a v3 entry's bytes depend only on its own batches: identical encodings at ordinal 0 and 10^6 after 1,000 prior shards (unit test); in the measure rig, bytes an entry at 40,000 unpublished records within 10% of 5,000 (evidence).
- AC-2: takeover replays exactly the records logged, for every shard, in: a sparse shard (one slice per 1,000 entries); a shard `L`'s slices do not name; a trim mid-span with replicas answering `Trimmed`; unknown-outcome entries not landed (`end` true) and resent (`end` false); `L` above the last confirmed add, recovered at close; several closed epochs; a forgotten epoch; restart in place; commit keys filtered out of `named`. Property test: the derived index equals the committer's `unpublished` trimmed at `L`'s trim, minus ordinals that did not land.
- AC-3: the v2 path (S3 log) refuses a v3 entry; the quorum path refuses a v2 entry.
- AC-4: with one survivor at a fixed 50 ms (250 ms in the test, for margin) and one fast, both holding every entry, calls to the slow replica are bounded (test) and replay at 40,000 records is within 2x of the both-fast case (Q4 rerun); the fast replica failing mid-replay moves reads to the slow one and replay completes.
- AC-5: a fence reads at most the span's header bytes plus one read's overhead an entry (headers-only, Q2); a takeover of 4 shards written apart reads at most 1.2x the journal in peer bytes, and a sparse shard's take reads only its own entries (Q3).
- AC-6: dropped (as built, see I2): no production path reads known runs of a quorum log without a fence.
- AC-7: a span past the index bound fails the fence closed (test with a lowered bound); the janitor cap counts every scanned header and refuses as before (test).
- AC-8: no S3 request added; S3 log blobs byte-identical (existing format tests); janitor and dead-log-pass request counts unchanged in their existing tests.
- AC-9: ADR 0901 carries the correction (Q1); measurements 1 and 2 of ebs-quorum-measure rerun, RESULTS updated (Q4).

## Sub-slices

- Q1: I1 + I2 (format v3, derived index, users moved, own-node split, bounds, janitor cap) + I5's ADR correction, AC-1..3, 6..8. One commit: v3 without the derived index would break takeovers.
- Q2: I3 headers-only read (replica, transport, reader), AC-5's fence bound.
- Q3: I4 replica choice and read size, AC-4, AC-5's take bound.
- Q4: reruns, AC-9.

## Risks

- One bad entry in the span now fails the fence for every shard, not only the shards whose runs named it (fail closed, as before for the named ones).
- The fence's scan is a step before the first replay, linear in the span (headers-only from Q2). A re-fence after the register moves (`refresh`) scans every closed epoch again, though a closed epoch's index never changes: a cache per closed epoch is left for when re-fences are measured to matter.
- Until Q2 the janitor's cap bounds header bytes, not bytes read: the scan reads whole entries (each at most a frame).
- `named()` may name shards whose records sit in the span but are already published at or above the trim point; adopt and the janitor skip them by sequence number (`through`, `max_seq_no_of`), at the cost of their descriptor, head and commit reads: counted by AC-8's tests.

## Design reviews

Two independent reviews of the draft (2026-12-09), each briefed with the draft, the finding, ADR 0901 and the code: both "accept with changes", both choosing A (derive the index at the reader) over B (replica-kept index: journal and snapshot state in the most-reviewed code) and C (capped runs: still about shards x 50 B an entry). Folded in: a format version, not a flag, as the marker (both); one derived index in `Fenced` with every user moved (both); streamed headers-only scan, `Trimmed` jumps, fail closed past a stated bound (both); own-node reads never scan (one); janitor cap redefined (one); headers-only replica read (one; the other raised nothing against it); run-sized reads near `MAX_KEPT` and latency keyed by node (both); ADR banner (both); named test cases, property test, peer-byte and memory criteria (both).
