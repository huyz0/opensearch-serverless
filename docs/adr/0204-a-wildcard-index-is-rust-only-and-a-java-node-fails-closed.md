# 0204: A wildcard index is Rust-only, and a Java node fails closed

**Status:** Accepted after two independent reviews (2026-12-10), briefed with the code and the options and not the conclusion. One said to build a Java-side refusal first; the other said not to, and to prove the failure and write the rule down. Both required the same minimum, the proof and the written rule, so that is what is done; the Java refusal is left out until the proof shows it is needed.

## Context

A `wildcard` field written by a Rust node uses the per-field doc-values format `Substring90` (ADR 0200). Java serverless shell nodes share the bucket and have no such format. Stock OpenSearch has a `wildcard` type of its own, so a Java node accepts the mapping and the failure would come when it opens the segments.

## Decision

- An index with a wildcard field written here is Rust-only. Every node that can hold its shards must be a Rust node: an operator deployment rule, as in ADR 0053 section 5.
- The failure of a Java reader is loud and does not damage the index. Shown on Lucene 10.6.0, the version in the stock OpenSearch 3.10.0 bundle, over a five-segment index the Rust writer wrote to disk: `DirectoryReader.open` fails with `IllegalArgumentException: An SPI class of type org.apache.lucene.codecs.DocValuesFormat with name 'Substring90' does not exist`, an `IndexWriter` force-merge fails with the same error (`this writer hit an unrecoverable error`), and the directory is byte-identical afterwards (compared with `diff -r` against a copy).
- No Java-side refusal is added now: it could not protect a Java node deployed before it, and the check would need a marker that a Java release would have to carry.
- Turning `serverless.wildcard.enabled` off leaves open indexes served and does not make them readable by Java nodes.

## Run: the Java shell's own open (2026-12-10)

`RustWildcardIndexOpenTests` (huyz0/OpenSearch, branch claude/project-thread-0jfo9y, `serverless/testkit`) takes a store a Rust node wrote (`write_a_store_for_the_java_shell` in crates/node/tests/server/boot_wildcard.rs: a wildcard index `logs` and a keyword index `plain`, one shard each, flushed) and activates both through `ServerlessNode.activation().activateWriter`, the real `ShardOpening` path, on the Lucene 10.5 of the Java build. Results, with engine assertions off as in production:

- The Rust-written keyword index opens: the two engines share the store layout.
- The wildcard shard fails each time with `IndexShardRecoveryException: failed recovery` caused by `IllegalArgumentException: An SPI class of type DocValuesFormat with name 'Substring90' does not exist`.
- The failed open gives the head back (the head no longer names the node), takes nothing else down (the open keyword shard keeps serving, no open shard is left for `logs`) and leaves the index service removed.
- Store requests: 34 for the first attempt (it also publishes the node's lease) and 12 for each later one, the same each time. Nothing runs in the background: with the shard released, a quiet two seconds issued none. So a retry happens only when a request for the shard activates it again, and each costs about 12 requests; a client that retries a poisoned shard in a loop pays that per try.
- With engine assertions on, a Rust-written commit of a keyword index tripped `max_unsafe_auto_id_timestamp is not found in commit` in the Java engine (`IndexShard.assertSequenceNumbersInCommit`). That was a real commit-compatibility gap, not about wildcard fields: a Rust refresh now writes the key as -1 when a commit has none (a Java engine's own value is kept), the same as `Store.createEmpty`. Tested in the writer (`shard_commit_data`); the Java run above was not repeated with assertions on.

Not run: a Java node in a fleet with a Rust node holding the same index (head contention), and the reader open path (`ShardReaders`, where a failed open abandons the shard and the next search tries again). An index that no Rust node holds stays unavailable until one does.

## Alternatives rejected

A Java-side refusal now (above). A marker in the index settings that Java nodes check: it needs a Java release and gives older nodes nothing.
