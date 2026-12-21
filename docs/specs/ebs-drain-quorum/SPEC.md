# EBS drain: writers' open epochs leave a draining node's quorum replica

Status: decided 2026-12-21 (three design reviews, below), from the kind run's open finding "a drain does not wait for other writers to roll their open epochs off the draining node's quorum log replica".

## Problem

Each writer's open quorum log epoch has three replicas: its own copy and two peers ([ADR 0901](../../adr/0901-quorum-write-log-for-ebs-indices.md) Q2). A drain ([ebs-drain](../ebs-drain/SPEC.md)) evacuates the copies a node holds, then answers `drained`. The operator then deletes the Pod and releases its disk. A drain does nothing about the peer replicas the node keeps for other writers' open epochs. Once its disk is gone, such an epoch has two replicas left. One more loss before the writer rolls (the writer crashing with its own disk lost, or the other peer lost) leaves it unclosable. That was half of the kind wedge. Writers roll off a failing peer only after `roll_after_seconds` (30 s), and only once appends to it fail. A drained node that keeps answering is never rolled off.

## Decision

A drain takes the node out of every writer's candidates at its start, writers roll their epochs off it on their own, and the drain says `drained` only once none of their epochs it holds is open.

- **Leaving.** At the drain's start the replica answers `Off` to incarnation calls and to an append for an epoch it does not hold yet (so a writer whose lease view lags cannot open on it), the node's lease drops its `quorum` flag, and the lease's `drain` field (written while a node drains) takes it out of `LeasePeers::candidates()`, the fallback for zones with no flagged node included. No writer opens or rolls an epoch onto it. Appends, seals, recoveries and reads of the epochs it holds are served as before, so every entry of those epochs keeps three copies until the roll.
- **Writers roll off it.** A peer missing from the candidates for `roll_after` is rolled past, on the append path as on the idle path. An append no longer clears the missing times. It notes them from the candidates instead (`Peers::listed`, which builds no list), so a peer seen back is timed afresh and a peer that left but still answers is rolled off. Which peer goes: a gone one first, unless the other peer is short of its watch, when the short one goes and the draining one stays as the remaining peer. When no set answers past the first, the other failing peer is tried. A draining node may stay the remaining peer of a roll and of a prepared set while its lease is live (`Peers::zone_of`), since it still answers: two peers draining at once roll one at a time. The rest of the roll is unchanged: `roll_after`, the `ROLL_BOUND` and cooldown gates, the replacement's choice and the close of the rolled epoch.
- **The drain waits.** Once nothing is held, the drain reads the register of each other writer with epochs held here, and waits as `waiting: {"quorum": n}` while `n` of them are open with this node in a fragment. A register that cannot be read keeps all of its writer's epochs. An absent register keeps none. The drainer's own writer is not counted: handing over its shards is the writer hand-over's job.
- **Not covered, by design.** A writer whose lease lapsed keeps its epoch open until a takeover closes it. The drain waits for that too, under the same reason. A writer that cannot roll (no replacement in a third zone with `degraded_zones` off, or its register at `ROLL_BOUND`) keeps the drain waiting. The status says `quorum`, and the operator adds a node to the zone first, or abandons the drain. There is no deadline after which a drain says `drained` anyway. A node whose replica is still replaying its journal counts as one open epoch. A node that keeps no local copies builds no drain, and a process that does not own its holdings record reports drained at once: neither leaves nor waits (a warning at start for the first). Drain nodes of one writer's two peer zones one at a time where a zone has a single node.

## Reviews

Three independent design reviews, each briefed with the code and the options (rule: no needs-Huy gate).

- All three chose leaving through the candidates plus a drain that waits on registers. Two required the `Off` incarnation answer and the fallback filter, because a node alone in its zone is re-offered unflagged.
- They split on how a busy writer is moved. Review 1 refused appends with `Full`. Review 2 kept appends and added a "gone from the candidates" trigger to the append path's roll. The tie-break chose the trigger. Refusing appends leaves every new entry on two copies for at least `roll_after`, the very risk being fixed, and on two copies with no end when no replacement exists. It also makes each ack wait on the one remaining peer, sends the drainer a re-planned run every 20 ms, and makes `Full` ambiguous with a real full disk. The trigger keeps three copies, needs no wire change, and stays inside the writer's roll code.
- Option B (a new `Leaving` refusal for a faster roll) was not taken: neither faster than `roll_after` nor worth a wire change. Option C (the drain seals the epochs) deposes the writer. Option D (wait only) never ends, since writers never roll off a healthy peer.

## Acceptance criteria

- AC-1: a writer whose epoch's peer leaves the candidates while it still answers rolls off it after `roll_after` while its appends keep landing, the leaving peer holding every entry the other peer holds until the roll; a takeover with the writer and the left peer both down replays every acked record. A peer missing for less than `roll_after` and seen back by an append is never rolled past.
- AC-2: a draining node is never a candidate, whether flagged or alone in its zone, and `listed` answers as the candidates do; a draining node with a live lease keeps its zone for `zone_of`; its replica answers `Off` to incarnation calls and to appends of epochs it does not hold after `leave()`, and still serves appends and seals of the epochs it holds; it no longer advertises, so its lease drops the `quorum` flag.
- AC-4: two peers of one epoch draining at once, one alone in its zone: the writer rolls the other off, keeps writing with the draining one as remaining peer, and replay keeps every acked record. A gone peer stays when the other is short (unit test of the choice).
- AC-3: a drain calls `leave()` once at its start; once nothing is held it answers `drained: false` with `waiting: {"quorum": n}` while `n` other writers' epochs held here are open with this node in a fragment, and `drained` after they close; a register that cannot be read keeps every epoch of its writer, an absent one none; a replica still replaying counts one; the node's own writer is not counted; held shards go first and the registers are not read while any is held.

## Cost

Register reads only while draining and only once nothing is held: one read per other writer with epochs held here, each time the drain looks again (1 s backing off to 30 s), until they close. No request while not draining. The writer reads the lease view from memory (no request) once per landed append, building no list: two passes over the view.

