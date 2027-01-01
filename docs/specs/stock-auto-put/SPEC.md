# Mapping updates on the Rust leader

A Rust member leading a stock cluster answers `indices:admin/mapping/auto_put`, the mapping update a Java data node sends for the fields a document added, as a Java cluster manager does (`TransportAutoPutMappingAction`, `MetadataMappingService.putMapping`): the merge is `oss-stock-mapping`'s ([ADR 0228](../../adr/0228-the-rust-leader-merges-mappings-with-a-port-of-java-s-mapper.md)), run as a batched leader task. Decided by three independent reviews: /mnt/project-files/stock-mode/m5-mapping-wiring-options.md, "Decision". `indices:admin/mapping/put` (`PUT <index>/_mapping`) stays refused by name until the index-name resolver it needs is ported.

## Scope

- **Wire** (`PutMappingRequest`, `AcknowledgedResponse`): the request read and written as 3.10.0 writes it; `validate`'s messages.
- **The task**: queued at `HIGH` with source `put-mapping [name/uuid]`, timing out after the request's manager timeout; batched; each task merged over the state the task before it left, a failure failing that task alone; an unknown index or uuid `IndexNotFoundException`.
- **Acknowledgement** (`AckCountDownListener`): every node of the published state and the commit counted; the ack timeout less the commit's time; none left answers `false` at the commit (the data node's ZERO timeout); a node's failure answers `false`; a publication failing after its commit answers through its acks or deadline, as the Java only logs it; a batch that changed nothing answers `true`; a leader stepping down answers its committed waits `false`.
- **Before queueing**: not leading, not committed and a full queue answer `NodeClosedException` (on which the Java sender retries with the next manager; `NotClusterManagerException` or `FailedToCommitClusterStateException` over the wire would fail the document); `validate` and a missing concrete index as `IllegalArgumentException`; a `metadata_write` block and a composite index refused by name; the put-mapping throttling threshold (`ClusterManagerThrottlingException`); beyond the Java, waits past the task queue's bound and queued sources past 64 MiB fail to commit, so the data node retries.
- **Answers**: the merge's exceptions keep their classes and causes over the wire.

## Acceptance criteria

- AC-1: the recorded `auto_put` and `put` requests and their answers read and write back byte for byte, and `validate`'s message is Java's.
- AC-2: the leader merges an update as `oss_stock_mapping::put_mapping` does, answers `false` at the commit with no time left, waits for every node's ack with time left, answers `false` on a node's failure or the deadline, and `true` for an update that changes nothing, without publishing.
- AC-3: in one batch each task merges over the last and a bad task fails alone; an unknown index or uuid is not found; validation, a missing concrete index, blocks, composite indices, the throttling threshold and a full queue are refused as above; stepping down answers every call.
- AC-4: a member answers with one boolean or the failure's exception, `NodeClosedException` where the sender retries, and registers `auto_put` only when eligible.
- AC-5: a task past its manager timeout times out (a negative one never does); a publication failing before its commit fails to commit and one failing after it answers `false`; a task that changed nothing beside one that did waits for the acks; published waits count against the bound, and queued sources against the byte budget.
- AC-6: on the stock rig with a Rust leader and no Java manager-eligible node, a Java data node indexes a document with new fields and the mapping holds them.

## Limits

- A member that does not lead answers `NodeClosedException` where a Java member forwards to the manager it knows; the data node retries once its state changes.
- A `metadata_write` block is refused by name, not as `ClusterBlockException` with its blocks, and a retryable block is not waited on.
- Each task recovers its index's mapping from the state, where the Java reuses one mapper per index per batch; batches are small, as a data node sends at most `indices.mapping.max_in_flight_updates` (10) updates at once.
- The waits of a trailing round dropped by a newer one answer `false` at their deadline, not at once.
