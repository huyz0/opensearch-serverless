# 0907: Commit manifests name the holders that confirmed them

**Status:** Accepted for the branch `feature/ebs-mode` (ADR 0900, [ebs-accept](../specs/ebs-accept/SPEC.md) EA-iv), 2026-12-11, after two independent design reviews that both proposed it (D2), with no tie-break needed on this point.

## Context

A search node reading a shard on node disks has no object-store copy to fall back on: it reads byte ranges from holders. Today it guesses holders from the copies ranking (`peer_candidates`), which is what the writer's gate asked last, plus `PEER_TAIL` more. The guess drifts: drains, repair and nodes joining or leaving move the ranking, while on an idle index nothing re-asks holders, and a node that does not cache the index ranks with no writer excluded. The writer's gate knows exactly which holders confirmed a commit before it is published.

## Decision

- The commit manifest (the shard's commit register value, also pushed to readers) gains an optional field `holders`: an array of node ids, at most 8 (`MAX_HOLDERS`, as many as an ask names sources), written last.
- The writer writes it only for a commit of a shard on node disks that its copy gate confirmed (`CopyGate::holders`), right before the swap; hybrid commits are unchanged byte for byte; the staged or short commit keeps the plain manifest, so a later swap writes the holders of its own round.
- Readers read at most 8 and skip the rest; a non-string entry is refused as corrupt. Readers ask the named holders first in each zone group, then the ranking.
- No request is added: the field rides in the register value and the push readers already read. A GET per node for holdings was rejected.

## Compatibility

The Java shell skips unknown manifest fields (`CommitManifest.fromStream`), and a Java build refuses an index on node disks altogether (descriptor `format: 2`, ADR 0900), so it never reads a manifest that carries the field. No Java change is needed.

## Consequences

- Readers of an idle shard on node disks keep finding its holders after the fleet changes, as long as those nodes still hold the commit.
- A manifest grows by about 100 bytes on a gated publish.
- Holders that confirmed after the publish (spares) are not named; the ranking still covers them.
