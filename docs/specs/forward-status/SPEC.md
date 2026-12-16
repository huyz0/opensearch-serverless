# A forwarded write keeps its owner's 503

## Serves

The goal that a node loss costs write latency, not errors (see [host-loss-writes](../host-loss-writes/SPEC.md)): a client retries a 503, not a 500. Ported from the EBS branch (b2e2966f), the part that applies to every index.

## Change

The native bulk answer carries a reason per failed item but no status. An owner that refused an item with 503 (`node_log_exception` with no epoch, a shard being taken over, a held write that ran out) came back through the forwarding node as 500 `forwarded_write_exception`.

- **Mark on the wire.** `bulk_handler::outcome` ends the reason of an item failed with 503 with `[serverless:unavailable]` (`cluster_owner::UNAVAILABLE_MARK`, through `cluster_owner::wire_reason`).
- **Status at the sender.** `cluster_owner::wire::result_of` answers a reason with that mark as 503 `unavailable_shards_exception`; other failures stay 500 `forwarded_write_exception`, conflicts 409, rejections 429.
- **One mark, only on a 503.** Before it adds the mark, the owner drops every mark the reason already ends with: its own onward forward's `[serverless:refused]` or `[serverless:unreached]`, a next owner's `[serverless:unavailable]`, or the same text quoted from a client's document. So a 400 never reads as a 503, and a two-hop 503 is marked once. The sender's write hold stays safe because the unavailable mark comes last (it places again only a reason ending with refused or unreached); dropping the onward marks is defence in depth, at the cost of the reason no longer naming why the onward forward failed.
- **The client does not see the mark.** The sender drops it from the reason it answers.

Not changed: the wire format, the hold's rules, and which items fail. Changed in effect: an owner's onward forward that timed out, was reset or answered badly (an outcome that may have applied) was 500 through a sender and is now 503, as the owner already answered it on one hop; a client may retry it, which an index by id survives and a create answers with 409.

## Acceptance criteria

- AC-1: an item its owner failed with 503 is answered 503 `unavailable_shards_exception` by the forwarding node; a 500 stays 500 `forwarded_write_exception`, a 409 a conflict, a 429 retryable.
- AC-2: an owner's own refused or unreached mark is not in the reason it sends back, and a two-hop 503 carries the mark once.
- AC-3: a non-503 failure whose reason ends with the mark (quoted from a document) is not marked and not answered 503.

## Test plan

- AC-1: `only_a_503_is_marked_unavailable_on_the_wire` in `crates/node/src/bulk_handler.rs` and `an_owners_unavailable_answer_stays_a_503_through_the_forward` in `crates/node/src/cluster_owner/wire.rs`.
- AC-2: `a_mark_of_this_nodes_own_onward_forward_is_not_passed_back` in `crates/node/src/bulk_handler.rs`.
- AC-3: `a_document_that_ends_with_the_mark_does_not_turn_a_400_into_a_503` in `crates/node/src/bulk_handler.rs`.

## S3 request budget

Unchanged: no store request is added or removed.

## Switch

None: a status mapping with no downside; no switch.

## Risks

- A Java peer or an older Rust node that sends no mark: its 503 still reads as 500, as before.
- A Java peer reading a Rust owner's answer sees the mark in the reason text.
- Statuses other than 409, 429 and 503 (a 403 write block, a 400 parse failure) still come back through a sender as 500; a follow-up.
