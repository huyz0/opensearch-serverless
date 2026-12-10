# 0204: A wildcard index is Rust-only, and a Java node fails closed

**Status:** Accepted after two independent reviews (2026-12-10), briefed with the code and the options and not the conclusion. One said to build a Java-side refusal first; the other said not to, and to prove the failure and write the rule down. Both required the same minimum, the proof and the written rule, so that is what is done; the Java refusal is left out until the proof shows it is needed.

## Context

A `wildcard` field written by a Rust node uses the per-field doc-values format `Substring90` (ADR 0200). Java serverless shell nodes share the bucket and have no such format. Stock OpenSearch has a `wildcard` type of its own, so a Java node accepts the mapping and the failure would come when it opens the segments.

## Decision

- An index with a wildcard field written here is Rust-only. Every node that can hold its shards must be a Rust node: an operator deployment rule, as in ADR 0053 section 5.
- The failure of a Java reader is loud and does not damage the index. Shown on Lucene 10.6.0, the version in the stock OpenSearch 3.10.0 bundle, over a five-segment index the Rust writer wrote to disk: `DirectoryReader.open` fails with `IllegalArgumentException: An SPI class of type org.apache.lucene.codecs.DocValuesFormat with name 'Substring90' does not exist`, an `IndexWriter` force-merge fails with the same error (`this writer hit an unrecoverable error`), and the directory is byte-identical afterwards (compared with `diff -r` against a copy).
- No Java-side refusal is added now: it could not protect a Java node deployed before it, and the check would need a marker that a Java release would have to carry.
- Turning `serverless.wildcard.enabled` off leaves open indexes served and does not make them readable by Java nodes.

## Not run

The Java shell's own `ShardOpening` on such a failure: whether a Java node that has claimed a shard head releases it when the open throws, and how often the reconciler retries. The shell's open takes the head term as an argument and releases the shard on a failed open, but this was read, not run. An index that no Rust node holds would stay unavailable until one does.

## Alternatives rejected

A Java-side refusal now (above). A marker in the index settings that Java nodes check: it needs a Java release and gives older nodes nothing.
