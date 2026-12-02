# A node that missed a hint learns of the change from a peer, not from its poll

Second slice of [meta-hint-relay](../meta-hint-relay/SPEC.md). A relayed hint leaves about `e^-12` of the cluster untold, and a node that was down, partitioned or passed over learns of a change only at its poll. Huy (2026-12-02): state, metadata and settings management together may cost just under 1% of the total, and propagation must still be robust and consistent. The repair costs no store request, so the poll can slow to a safety net.

Decided with the relay by two independent reviews: both chose a pull-based repair beside the push.

## Change

- A topic can be **tracked**: it has a generation, the one this node has applied of it (`Topics::track(topic, generation)`; at most 64). The cluster settings topic is tracked by the register generation the node has put in force; a topic with no generation (a schedule, a plugin's) is only hinted.
- Every `OSS_META_PROBE_MS` (default 5,000, 1 to 3,600,000) a node sends one random live peer a signed `internal:serverless/meta/digest` call carrying its (topic, generation) pairs; the peer answers with its own. Each side reads every topic the other has applied more of (through the topic's own read, at most once a gap). A node with nothing tracked sends nothing.
- A generation only grows for one register, so a peer ahead means a change this node has not read. A peer behind reads it itself on its own next probe or the answer it gets.
- A message from a node without the action is a failed call and costs nothing; the digest is advisory like the hint.
- No switch: the exchange is a few hundred bytes to one peer every few seconds, no store request.

## Acceptance criteria

- AC-1: the digest round-trips its pairs, an empty one too, and refuses more than 64 pairs, an empty or over-long topic and a truncated message.
- AC-2: a node reads exactly the tracked topics a peer has applied more of, and none it is level with, ahead of, or has no read for.
- AC-3: a digest lists each tracked topic with its generation; tracking is bounded and a held topic can be replaced.
- AC-4: the handler answers with what it had before the exchange and then reads what the peer had more of; a malformed digest is refused without a read.
- AC-5: a booted node whose poll is an hour away and that was sent no hint learns of a cluster settings change another node polled in.
- AC-7: over 10,000 nodes with one informed at the start, probe rounds reach all of them in at most 30 rounds (12 seen), and in at most 6 when the relay told all but 10.
- AC-6: `OSS_META_PROBE_MS` is a whole number of milliseconds from 1 to 3,600,000, refused by name otherwise.

## Cost at 10,000 nodes (arithmetic, not measured)

- S3: none. The exchange is transport; the read it causes is the one the poll would make, once per change per node.
- Messages: one signed call out and one answer a probe, 0.2 a second each way a node (a few hundred bytes), 2,000 calls a second cluster-wide, about 400 bytes each. CPU: one MAC and a map walk of at most 64 entries; no extra thread beyond one timer.
- Convergence: a change one node has applied spreads as a push-pull rumour, 12 rounds at 10,000 nodes in the model (`a_change_one_node_has_reaches_all_ten_thousand_in_few_probe_rounds`, one node informed at the start, every node probing one random peer a round), so about a minute at 5 s a round for the last node; most nodes have it from the hint in under a second.
- The settings poll then drops from 10 s to 10 min (0.1 GET a node a minute, 0.6% of an idle node's roughly 16.7 requests a minute, under the 1% Huy set for state, metadata and settings together): it is the last net behind the relayed hint and the probe. Worst case a node that missed the hint and has no peer to probe sees a change at its poll, 10 min.
