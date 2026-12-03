# The commit manifest's live document count

## Serves

Index state management's `min_doc_count` (docs/specs/ism), `_cat/indices` `docs.count` and `_cat/shards` `docs`, which have no number to read: no record holds a document count. This slice records the number and reads it back; no route or runner uses it yet.

## Change

[ADR 0111](../../adr/0111-a-commit-manifest-carries-its-live-document-count.md): the commit manifest gets an optional `docs` key, the live documents of the commit's segments.

- `oss_format::encode_with_docs` writes `docs` after `lengths` and `digest`; `CommitManifest.docs` reads it (negative when absent). A non-integer or negative `docs` is refused; a manifest without it parses as before.
- `Shard::live_docs()` is the sum of the live documents of the segments of the commit the last refresh opened; `None` when the shard has no commit.
- The writer's routine and forced publishes and a takeover's replay publish give the publisher that count with the digest, and the manifest it uploads carries it. A publisher spends what it was given on its next publish even when that publish fails early.

## Acceptance criteria

- AC-1: a manifest with `docs` round-trips through `encode_with_docs` and `CommitManifest::parse`; one without it (the Java's, and `encode`'s) parses with `docs` negative; a `docs` that is not a non-negative integer is refused; the key is written after `lengths` and before `wal_ordinal`.
- AC-2: `Shard::live_docs()` equals the number of live documents after documents are indexed and some deleted and the shard refreshes, and is `None` before any commit.
- AC-3: the manifest a node's writer publishes carries `docs` equal to the live documents it holds, after a replace too, and so does the commit a takeover publishes after replaying the predecessor's log.

## Test plan

`crates/format/tests/manifest_docs.rs` (AC-1), `crates/writer/tests/it/shard_docs.rs` (AC-2), `crates/node/tests/roles/manifest_docs.rs` (AC-3).

## S3 request budget

No request changes: the key rides on the commit register value each commit already writes, a few bytes larger.

## CPU and memory

One sum over the segment readers of the shard's open reader, once a commit; no allocation.

## Risks

- A Java writer does not write the key; every consumer reads absent as unknown, never as zero (ADR 0111).
- The count includes nested child documents, as the Lucene document count does, so it reads high against `_count` on an index with nested fields (ADR 0111).
