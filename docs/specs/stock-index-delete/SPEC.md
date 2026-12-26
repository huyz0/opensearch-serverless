# Reclaiming a deleted hybrid index's storage on Rust members

## Serves

Milestone M3 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md): a `hybrid` index deleted through Java (by a user, or by the [stock switch](../stock-switch/SPEC.md)'s rollback) leaves its bucket storage behind today: segment blobs, commit registers, landing records, shard heads and its settings record. Nothing reclaims them.

## Decision

Options brief `/mnt/project-files/stock-mode/m3-stock-delete-options.md` (project files), section "Decision". Two independent reviews agreed on the following:

- **Evidence:** an index counts as deleted only when its uuid is gone from the applied metadata and the state's graveyard holds it. Absence alone is not proof.
- **Who reclaims:** one designated member files a stock reclaim intent. It sits under its own prefix, keyed by the tombstone's time, and is written by conditional create.
- **Drains:** drains are one-shot, so there is no periodic LIST.
- **Missed deletes:** a persisted watermark covers deletes no member saw.
- **Writers:** a deleted index's writers are dropped without publishing.

The work ships in three slices: a (writers), b (intents, drain, purge), c (watermark).

## Acceptance criteria

- AC-1: (slice a) a member holding a copy of an index the applied state deleted lets the copy go without publishing it. This holds whether the copy is a writer, a replica's open shard or a close still owed. A close owed for any shard of that index, even one kept from an earlier state whose copy the member no longer holds, is forgotten with the state that deleted it and never retried; nothing more is PUT for it. A copy of an index that is merely absent from the state, with no tombstone, is closed as before, publishing what it holds. A restore copy of a deleted index already stops and lands nothing (stock switch slice 2a).
- AC-2: (slice b) once a deleted hybrid index's intent falls due, its shard prefixes, heads and unreferenced settings records are gone from the bucket. Only one member files the intent. A member with no deletes makes no reclaim requests at idle.
- AC-3: (slice c) a hybrid index deleted while no member was up is reclaimed after a member next applies a state, at the cost of one watermark read plus one probe per tombstone newer than the watermark.

## Not in slice a

What the drop leaves is AC-2's: the storage itself. A writer whose pipeline is busy at the drop is released when its last group leaves, as a serverless delete releases it. A member that stops before it finishes applying the deleting state closes the copies its ledger still holds, publishing them (a narrow window; slice b's delay, longer than a state's publication, covers it). A publish pass already past its failed-slot check when the drop arrives finishes its PUTs: slice b's intent falls due well after the tombstone. The dropped shard's head is not given back; slice b's purge removes it, and until then a dead-log collector sees it held and retries.
