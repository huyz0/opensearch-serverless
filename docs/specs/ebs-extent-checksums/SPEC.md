# Checking every copied extent's checksum before it counts

## Serves

[ADR 0900](../../adr/0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md), slice 3 of [ebs-peer-reads](../ebs-peer-reads/SPEC.md), and the order decided after the [opt-in measurements](../ebs-opt-in/SPEC.md#what-the-measurements-say): checksums come before holders copy from a peer, because today a holder confirms on length alone. One holder that wrote bad bytes, read from a peer that holds bad bytes, would seed every holder after it, and each would be counted as a copy.

## Where things stand

- Every copy to local disk goes through `RelayCopier::copy_one` (`crates/blob/src/copy/relay.rs`): one ranged GET from the source, S3 or a peer's `PeerBlobStore`, streamed into `FsStore::create_streamed`. That writes a staged file, checks its length, fsyncs it, then links it into place. A reader's own copies, a holder's pinned copies (`local_copy/held.rs`) and peer reads all use it.
- Nothing checks the bytes. A file already on disk with the right length counts as held (`relay.rs`, `held.rs` `on_disk`).
- What is copied is an extent (docs/specs/extent-copy). A holder's extent is one manifest entry, one whole Lucene file (`copy_gate/plan.rs` `resolve`). A reader's extent is NOT: `LocalCopies::opened` runs the file ranges through `oss_blob::copy::plan`, which joins ranges of one key that touch, and segment blobs and packs lay files back to back (`writer/src/publish/upload.rs`, `packed.rs`). So a reader's extent is usually several files run together, and the boundaries are lost once planned. (The first draft said every extent was one file; both reviews found it false.) Nothing in the data path encrypts.
- `oss-format` already has a streaming footer checker for restored stock files (`format/src/stock/file_check.rs`), but `oss-blob` depends on neither it nor `crc32fast`.
- A peer whose bytes fail a check after its GET answered is not blamed today: `Watched` records `Answered` (or `Local` when the sink refused), and `peers.rs` returns the error without trying S3.
- A Lucene file ends with a 16-byte footer: `FOOTER_MAGIC` (0xC02893E8), an algorithm id of 0, and a CRC32 of every byte before the checksum field, as a long whose upper 32 bits are 0 (Lucene `CodecUtil.writeFooter`). The commit manifest carries names, locations and lengths but no checksums (`crates/format/src/manifest.rs`). It is a format the Java shell shares.

## Options for review

- **O1, where the expected checksum comes from.**
  - (a) Each file's own footer: the copier works out the CRC32 of the bytes as they stream and compares it with the footer's. No format change.
  - (b) Checksums added to the manifest, which changes the format the Java shell writes and reads.
  - (c) The writer sends each extent's checksum in the confirm request, which needs a new action name. It covers holders only.
- **O2, where it is checked.**
  - (a) In `RelayCopier::copy_one`, inside the fill closure, so a bad extent errors before its staged file is linked and leaves nothing on disk. This covers every copier.
  - (b) Only in the holder's pinned copies.
- **O3, an extent with no valid footer.** That is one shorter than 16 bytes, one without the magic, or one with an algorithm id that isn't 0 or nonzero upper bits.
  - (a) Refused as corrupt, failing closed: every Lucene codec file and `segments_N` has a footer.
  - (b) Copied unchecked and counted.
- **O4, what a mismatch does.**
  - A new `BlobError::Corrupt` from the copier.
  - From a peer: blamed on the peer (its miss window for failures), and the copy goes to the next source (S3).
  - From S3: the copy fails (`CopyFailed` to a writer), counted in a new `corrupt` stat.
  - Either way no file is left.
- **O5, a switch.** Under the build rule, no switch if the measured cost is negligible. CRC32 with `crc32fast` runs at several GB/s against a default pace of 128 MiB/s. Measure it, then decide between always-on and a setting.
- **O6, files already on disk.** They are not checked again on the `present` path, which trusts its own fsynced write, or at the start-up rebuild. Or they are checked again at the rebuild, which reads every byte held.

## Decisions

Two independent reviews agreed on every option; no tie-break. Both found the false claim above and the peer blame hole.
- **O1 (a), each file's own footer.** No format change; covers every path. Every file a commit lists comes from Lucene or a codec that writes a footer (`files_of_infos` in `writer/src/index/shard/commit.rs`; the vector codecs; restored stock files are footer-checked already). Pack sidecars and `{segment}.seg` are blob names, not manifest entries.
- **O2 (a), in the copier, file by file.** `Blob` (already `#[non_exhaustive]`) gains the lengths of the files that make up its run, in order. `RelayCopier` checks each file's footer as the bytes stream, inside the fill closure, so a run still costs one GET and a bad one leaves no file and gives back its slot. A blob with no file lengths is copied unchecked, as today: the generic copier keeps serving other callers and its own tests. Every node caller passes them: the holder one length, the reader the lengths `plan` now keeps for each run (`plan` joins touching ranges and exact duplicates only, so a run is exactly its files). The checker is a small streaming CRC32 and footer parser in `oss_blob::copy`, with `crc32fast` added to `oss-blob` (the workspace already pins it); the stock checker in `oss-format` checks more (headers) and stays.
- **O3 (a), fail closed** for a file with lengths given: too short, no magic, bad algorithm id or nonzero upper bits are corrupt. A zero-length entry has no bytes to check and copies as today, with no GET.
- **O4.** A new `BlobError::Corrupt`. A peer that served it is put in its failed window (`peers.rs` gets a `Corrupt` arm whatever `Watched` recorded), counted in a peer `corrupt` stat, and the extent is copied from the next peer asked, else S3, in the same batch. From S3 the copy fails: the holder answers `CopyFailed`, the reader backs the extent off, and both count it in a local-copy `corrupt` stat, not `failed`. A corrupt object in S3 is retried on each backoff and never succeeds; the stat shows it.
- **O5.** Measure; always on with no switch if the cost is negligible, since a switch that turns off a fail-closed check has no safe default.
- **O6. No re-check** on the `present` path or at the start-up rebuild: a local key names a run, not its files, and re-reading every held byte at start costs disk reads in proportion to what is held. Every new file is checked before its fsync and link. Gap: files copied before this change are trusted on length for as long as they are held, and a peer serving one of them gets blamed for every shard while its own reader keeps using the file.

## As built

- `oss_blob::copy::footer::RunCheck` checks a run of files as chunks stream; `Blob.files` and `Blob::files`; `RelayCopier::copy_one` feeds it inside the fill closure and returns `BlobError::Corrupt` (a new variant), so the staged file is discarded and the slot given back; `plan_runs` and `Run` keep each run's file lengths (`plan` stays for other callers); `lucene_file` builds test files. `crc32fast` added to `oss-blob`.
- Node: the reader's queued batches carry each run's lengths (`plan_runs` in `LocalCopies::opened`); the holder passes one length an extent; `Shared::blob` builds the checked blob; `Stats.corrupt` and `PeerStats.corrupt`; `peers.rs` blames a peer for `Corrupt` whatever the watch saw (not when refused before any read) and moves on to S3; `Node::copy_stats` for booted tests.
- The local copies' older unit tests copy plain bytes, not Lucene files: they build their copies through a test-only flag (`#[cfg(test)]`, `Shared.unchecked`) that skips the check. No node can set it; the new tests (`local_copy/tests/checksums.rs`) and the booted suites run the check.
- Measured, provisional (this sandbox, 4 cores, release): the run check over 64 KiB chunks runs at about 12,000 MiB/s, so checking at the default 128 MiB/s copy pace costs about 1% of one core. Negligible: always on, no switch.

## Acceptance criteria

- AC-1: A copied file whose bytes match its footer is linked into place and counted as copied. Unit test in `crates/blob` over a Lucene-shaped file.
- AC-2: A run of three back-to-back files passes, and a flip in the middle file fails the copy with `Corrupt`. So does a flip in the last file's CRC field. No file is left under the local key, and the `Extents` slot of a copier built `with_extents` is given back. Unit test.
- AC-3: A file too short for a footer, with no magic, with a bad algorithm id or with nonzero upper checksum bits is refused as corrupt. A zero-length file copies as before, with no GET. Unit test.
- AC-4: A blob with no file lengths copies unchecked, as before: the existing `oss-blob` copy tests pass unchanged.
- AC-5: `plan` keeps each run's file lengths, joining touching ranges and exact duplicates only. Unit test.
- AC-6: A peer whose GET answered but whose bytes are corrupt is blamed (`peers.rs`), counted in the peer `corrupt` stat, and the extent is copied from S3 in the same batch; another shard's copy does not ask that peer. Unit test over a fake peer.
- AC-7: A holder whose copy from S3 is corrupt answers `CopyFailed`, and the local-copy `corrupt` stat counts it. A reader's corrupt copy is backed off and counted the same way. Unit tests.
- AC-8: Every file a booted writer's commits list passes, with packs on (adjacent files in a reader run) and on holders: `cargo test -p oss-node --all-features --test ebs_copy_confirm_boot --test ebs_publish_after_copies_boot --test ebs_peer_reads_boot --test ebs_opt_in_boot --test ebs_confirm_timeout_boot --test ebs_drain_boot --test ebs_repair_boot` passes, and a booted test checks that `corrupt` is 0 and copies were made.
- AC-9: The check's CPU cost is measured (MiB/s of CRC32 and footer parsing on this machine, provisional) and written in VERIFIED.md, with the decision on a switch.

## Notes from the code reviews

- An S3 object shorter than an extent's range used to fail the copy's length check and count as `failed`; with files named it now counts as `corrupt`.
- `plan` (which joins overlapping ranges) keeps no node caller; it stays as the generic planner beside `plan_runs`.

## S3 request budget

None added on the success path. A corrupt peer copy costs the S3 GET it would have cost without peers.

## Risks

- A file in a commit that is not a Lucene file with a footer would never copy under O3 (a). AC-6 guards against that on what the Rust writer produces. A file the Java shell writes without a footer would show up as `corrupt` in stats.
- The CRC only catches corruption in transfer or on the source. A matching CRC over the wrong file of the same length is not caught. The key and offset come from the manifest, as they do today.
