# 0910: The state role backs up its groups to an object store and restores them into empty voters

**Status:** Accepted for the branch `feature/ebs-mode`, 2026-12-18, after two independent reviews and a tie-break (see "Review"). Slice G6 of [ADR 0908](0908-ebs-metadata-and-membership-without-the-object-store.md).

## Context

ADR 0908 M3 makes a backup of the state role a precondition for running `metadata.backend: group` without a bucket: a Raft group survives the loss of a minority of its voters, but losing a majority of voter volumes (a whole cluster lost, an operator wiping disks, a bug that corrupts every replica alike) loses every register with no way back. Huy asked (2026-12-18) whether a cluster going down loses state-role data: it does not while a majority of voter volumes survives, and this ADR covers the case where they do not.

What exists ([ADR 0903](0903-the-state-role-persists-a-wal-and-snapshots.md) to [0906](0906-the-state-role-splits-its-keys-into-ranges.md)):

- Each group replica writes snapshot files `snap-<index>`: CRC frames, a header with index, term, digest, configuration and range bounds, then the registers, then a trailer that is the commit marker. A snapshot covers only applied, so committed, entries; any replica's snapshot is a valid state of the group.
- A host snapshots every `serverless.state.snapshot_every` entries (100,000), so a snapshot can be far behind.
- Group 1 (the root) holds the range map `ranges/<start>` -> group id (8 bytes) and `members/desired`. Data groups (2 and split children) each serve `[start, end)`. Today every voter holds every group (ADR 0908: no range placement until G5).
- `Host::seed` writes a group's first snapshot at index 1, term 1 into an empty directory; split children start that way, from a cut.
- A node's boot opens group 1 in `serverless.state.dir`, children in `<dir>-g<id>`, writes `<dir>.opened` markers, and refuses a directory whose marker stands while its identity is gone.

## Decision

### B1. What a backup is: the groups' own snapshot files, gathered into a set

- A **backup set** is one snapshot file per group, uploaded byte for byte (the file's trailer and CRCs make a torn or damaged copy detectable on restore), plus a small **set manifest** naming each group's object with its index, term, digest, length, whole-file CRC32 and bounds.
- A set is written only if it **tiles the key space**: the root's map lists every data group in the set, each data group's bounds are exactly `[its start, the next start)` (the last open-ended), and no group has a split pending. A round that catches a split half done is dropped and retried at the next interval. This is what makes a restore of independently timed snapshots consistent as a map: no key is served by two groups or by none.
- Across groups a set is **not a single point in time**: each group's snapshot is its own committed prefix, taken a few seconds apart. Protocols that span groups (a descriptor in one range, its shard heads in another) see the same thing as after a restart where groups recovered to different points, which every register protocol already tolerates (ambiguous `Err`, create-if-absent and CAS). This is stated, not hidden: a restore is a recovery to "recent", per group.

### B2. Who takes it: the node leading group 1, from its own replicas

- One thread per node (`Backup`), enabled by `serverless.state.backup.enabled` (default off). Every `serverless.state.backup.interval_millis` (default 15 minutes) it acts only if this node leads group 1. Leadership moving mid-round is harmless: sets are written with create-if-absent under a sequence number, so two runners cannot overwrite one another.
- For each group this node holds it asks the group's driver for an **export**: the driver takes a snapshot now if anything applied since the last one (the ordinary snapshot path, so it also compacts the log), and hands back the file's open handle and header. A follower's replica is as good as the leader's: it exports what it applied.
- A group in the root's map that this node does not hold fails the round and is reported. Today that cannot happen; when G5 places ranges on voter subsets, the export of a placed group moves to one of its holders (ADR 0909, written by G5).
- The export is the **ordinary snapshot path forced**, only when something applied since the group's last snapshot; the driver hands back an open handle, so a later prune cannot pull the file away mid-upload. Order: data groups first, group 1 last, so a split finishing during the round shows as a root that names a child the round has no file for, and the round retries.
- A runner whose replica is behind the group's entry in the last set (a follower lagging its leader) retries rather than write a set that goes back in time. A runner that stopped between writing a set and moving `latest` leaves the pointer behind; the next runner looks for sets past it (one GET each, up to 16). A runner rechecks that it leads before writing a set, and prunes only while its set is still the one `latest` names.
- **Idle costs nothing:** a group whose snapshot index equals the one in the last set it wrote is not uploaded again; the new set reuses the object key. If no group changed, no set is written and the round makes no request.

### B3. Where it goes: an object store named by node settings

- `serverless.state.backup.store`: `fs` (a directory, `…fs.location`) or `s3` (`…s3.endpoint`, `…s3.bucket`, `…s3.region`, `…s3.base_path`, credentials `…s3.access_key`/`…s3.secret_key`, which may come from the environment through the node settings file's `${VAR}`). These are node settings, not cluster settings: restore reads them on a node with no state at all, before any cluster setting exists. A second region is a second bucket named here.
- Through `oss-blob` (metered, `S3Store` or `FsStore`), under the prefix:
  - `groups/<group>/<index>-<term>-<digest>`: a snapshot file, written once (create-if-absent); a failed round leaves at most one orphan per group at a key the next round reuses.
  - `sets/<seq>`: a set manifest (create-if-absent), `seq` 20 digits.
  - `latest`: the newest set's sequence number (put), read by the next runner and by an operator choosing what to restore.
- **Retention:** `serverless.state.backup.keep` sets (default 24). After writing a set, the runner deletes the oldest set beyond `keep` and every group object that set names and no kept set names. The runner holds the kept manifests in memory, read once (one GET each) when it first runs as leader; no LIST.
- Requests per round with changes: one PUT per changed group (multipart for large files), one create for the set, one PUT of `latest`, deletes for dropped objects. Per cluster, not per index; zero when idle.

### B4. Restore: into empty voters, at boot, from a named set, ahead of everything the lost cluster issued

- `serverless.state.backup.restore_set` (a sequence number; unset by default) on every voter of the new cluster, with the same `store` settings. At boot, a voter that is not a joiner, whose group-1 marker does not exist (it never completed a boot), and that names a set:
  1. clears every state directory and marker of its own (`serverless.state.dir`, `<dir>-g<id>`, their `.opened` markers): a boot that never completed holds nothing anyone relies on, and a half-done restore is redone from the start;
  2. reads the manifest, downloads each group's file into a scratch directory, checks its whole-file CRC and length against the manifest, and parses it with this node's group byte cap: a file that does not parse (a torn copy, or a group larger than the cap) fails the boot loudly, never seeds an empty group;
  3. seeds each group (`Host::seed_at`) into its directory: group 1 into `serverless.state.dir`, every other group into `<dir>-g<id>`, with a marker for each child;
  4. then the ordinary boot opens and reopens them and writes the group-1 marker last.
- Every file is fetched and checked, and the set's bounds checked to tile the key space, before any group is seeded. A finished restore writes `<dir>.restored` (synced) last; a crash before it leaves neither that nor the group-1 marker, so the next boot clears this voter's state directories and markers and restores again. After it, the boot never restores or clears again, even if it crashes before its own marker: the replicas may already have voted. A directory held open by another process is never cleared (its lock is taken first).
- **Seeded ahead of the lost cluster.** Each group is seeded with its registers, bounds and used child ids, the **new** voter list (`serverless.state.voters`; the backup's configuration names a cluster that is gone), and three shifts the same on every voter:
  - **index and term** are the backup's plus 2^32. Every voter of the lost cluster has a lower term and a lower last log term, so it can never win an election or a vote against a restored replica; if one comes back with its old volume, it follows the restored leader, which overwrites its log by a snapshot (ordinary Raft: its entries conflict by term). Every change-feed token handed out before the loss is below the restored snapshot index, so it gets "too old" and its reader lists again, instead of resuming into a history that was lost. Range epochs (old log indices) stay below the new index.
  - **generations** are raised by 2^40. A holder still alive on a data node with a generation issued after the backup (a lease, a shard head, a commit register) cannot match a register again: its CAS fails, and a lease holder self-fences, as on any lost register. Generations start below 2^62, so restores have room under the Java's signed range (2^22 restores).
  - Nothing else changes: keys, values and the root map are the backup's.
- **Every voter must restore the same set.** A voter started empty beside restored ones could elect an empty group with another empty voter before the restored replicas reach it; the restored ones win afterwards (higher term and log) and overwrite it, but any write that empty group acknowledged meanwhile is lost. The setting is documented as "on every voter, the same set". A node that already ran or already restored (group-1 marker or `<dir>.restored` present) ignores the setting and its boot line says so, so leaving it in the file after a restore is harmless; a joiner refuses it.
- **What a restore loses, and what it brings back.** Everything written after the set was taken, in every group, and the cut across groups is not one instant (B1). Indices deleted after the set come back pointing at data that may be gone, and a writer may find a commit register older than its local segments. A restore is a rollback of the whole cluster, done with every node restarted; reconciling data nodes with a rolled-back catalog is outside this ADR.
- There is no route to restore into a running cluster: that would roll registers back under live writers.

### B5. Rejected

- **A logical export through the client** (list and get every key): a read per register, at the leaders, for 20 to 40 GB per cluster, and no snapshot boundary at all. The snapshot file is already the bounded, checked form.
- **Each group's leader uploading on its own schedule, and restore picking the newest of each:** without a set, a restore can pair a root map from before a split with a parent shrunk after it and lose the upper half. Picking compatible files at restore time needs history and a search; checking at backup time is simpler.
- **Restoring at index 1 and term 1** (the path split children take): a surviving old voter, at a higher term with a longer log, would win and overwrite the restore, and feed tokens would resume silently once the new log passed them. **Restoring at the backup's own index and term:** an old voter whose log runs past the set would win the same way. Shifting both ahead of anything the lost cluster could have reached fences old voters without a new field on the wire.
- **An incarnation id on every replica message:** fences the same old voters, but changes the frame that the transport and the quorum-placement work share; the shifted term does it inside Raft's own rules.
- **Restore into a running cluster:** rolls registers back under writers that hold newer generations; the protocols fence forward, not backward.
- **A cluster setting for the target:** unreadable on a node that has no state, which is exactly when restore runs.

## Consequences

- An `ebs` cluster can lose every voter and come back to its last set, older by at most the interval plus a round.
- Limits: the shifts stay ahead of the lost cluster only while it ran fewer than 2^32 log entries or terms per group after the set was taken; restoring an older set into a cluster that was itself restored is safe under the same bound. A forced snapshot per changed group per interval also changes the snapshot cadence from `snapshot_every` alone: a lagging follower is sent a snapshot sooner.
- One more node thread, active only on the leader of group 1. A forced snapshot per changed group per interval: the snapshot scan blocks that group's applies while it runs (ADR 0903), so the default interval is long (15 minutes) and the setting says so.
- The backup holds every register, so it inherits their sensitivity: the bucket must be as protected as the cluster's own. Encryption at rest is the store's (SSE); not added here.
- Done (ADR 0909 P7): a group the root's leader does not hold is exported and uploaded by that group's own leader. Open: a restore drill measured on RustFS at gate scale; a restore check that compares a set against a live cluster.

## Review

Two independent reviews (2026-12-18), each briefed with the options and the code, agreed on the unit (each group's own snapshot file), a set written only when the snapshots tile the key space, the root group's leader exporting from its own replicas with per-group keys so G5 can move uploads to each group's holder, sets fenced by create-if-absent, node settings for the target, a restore named by set number at a voter's first boot, and retention from in-memory manifests without LIST. Both required: fencing a surviving old voter, raising generations so a stale holder never matches, refusing to seed from a file that does not parse, clearing a half-done restore, and holding the uploaded file open against a prune. They split on how to seed: one at index 1 term 1 with an incarnation id on every message, one at the backup's own index and term. A tie-break review checked a third shape against the code (index and term raised by 2^32, generations by 2^40, no wire change) and recommended it with three fixes, all taken: a replica restored from a snapshot takes the snapshot's term (without it the first leader appended entries of term 1 and an old voter could win: planted fault and test); the restored configuration keeps every old id as held and removes those not voting again; range epochs move to the seed index. Not taken: a whole-file hash beyond CRC32 (the frames carry their own CRCs), an intent record per set (deterministic keys bound a failed round to one orphan per group), credentials from a platform chain (`oss-blob` signs with static keys; the node's own or an environment pair).
