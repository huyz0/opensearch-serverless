# Retire disposable shard checkpoints before reclamation

A standalone shard can cache one published manifest for later acquisition.
Its cached copy may lag a merge. Retire the copy if a delete would break it.
Only an explicit hold keeps the captured files live. This is a primitive for
a future branch catalog. It does not publish a cluster checkpoint.

## Acceptance criteria

- AC-1: Capture reserves the slot before reading the authoritative commit. A conflict or failed read cannot publish stale bytes. Reject node packs.
- AC-2: A live sweep retires an overlapping disposable checkpoint before deleting any candidate. A stale acquisition fails, including after a failed blob delete.
- AC-3: An acquired checkpoint keeps its named blobs through a restart. Unrelated garbage remains collectible. A stale release cannot release a new hold.
- AC-4: Dry runs never mutate. Malformed records, lost races and failed retirement fail closed. Abandoned captures can be cancelled.
- AC-5: Disabled collectors and sweeps without eligible watches make no extra requests. Enabled sweeps with eligible watches read one slot per shard batch, with at most one conditional retirement and no extra LIST.
- AC-6: A persisted, default-off node setting selects the guard at startup. A node pass with the guard on refuses to delete under a malformed slot.

## Budget and scope

Capture uses one conditional create, a manifest GET and a CAS. Acquisition
uses a GET and a CAS. Release uses a conditional delete. Cold conditional
operations may need one ETag GET. No new foreground or periodic requests.
Use the existing sweep buffer. Only standalone term files are eligible.
Every collector for this namespace must participate. Index deletion and
orphan purge require independent protection before exposing branches.
