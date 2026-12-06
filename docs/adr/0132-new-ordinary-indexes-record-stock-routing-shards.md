# 0132. New ordinary indexes record stock routing shards

Status: Accepted after independent review, 2026-12-06

## Context

Stock OpenSearch 3.10.0 hashes documents over 768 routing shards for a three-primary index before mapping the routing shard to a primary. Serverless historically used three routing shards when the descriptor omitted the setting. Searches with equal relevance scores used shard order in both engines, and returned different document IDs first because the write paths placed them on different primaries.

## Decision

When Rust REST creates an ordinary multi-shard index, write stock's calculated `index.number_of_routing_shards` into the index descriptor if no value was supplied. Use the same calculation as the stock metadata writer. The descriptor also carries the count as `index.serverless.routing.shards` for the Java shell. Older Java shells ignored explicit `index.number_of_routing_shards`, so the shell uses the internal value to recognize the new descriptors without changing placement for its existing indexes.

## Consequences

Existing descriptors keep their original routing. Reindex an existing index into a new index to adopt stock placement. Single-primary and unit-routed indexes keep their current placement. Both settings ride in the descriptor write the create already makes. In a mixed deployment, upgrade the Java shell before upgrading Rust nodes that create indexes. The internal count stays in the shared descriptor and is excluded from public settings and stock exports.

Native snapshots keep both counts. A restore with index settings overrides preserves both counts, so restoring the same segment content preserves its routing.

The Rust settings response omits the inferred count as stock does. Explicit routing settings remain visible.

The alternative of changing the read fallback would send lookups and later writes to different primaries for existing indexes. An LTR-only tie key would mask placement differences and leave rescore windows split differently across primaries.
