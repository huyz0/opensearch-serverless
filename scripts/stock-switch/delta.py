"""`switch.py --via snapshot --delta`: the target is restored from a warm
snapshot while the source still takes writes, so under the block only the
files written since are copied (docs/specs/stock-switch, slice 2b).

1. Before the block: a warm snapshot of the source is restored as the
   target, waited for and recorded, as a `--via snapshot` restore is, then
   closed.
2. Under the block: the snapshot of the blocked source is taken (it is
   incremental), the target closed if a resumed run finds it open, and
   the snapshot is restored into it. Java keeps the target's uuid, so each member finds its earlier
   landing and copies only what the warm snapshot did not hold.
3. A member that cannot land the delta (the warm snapshot is gone, the
   shard's head is held or names a writer, its manifest has no landing
   record) fails the copy by name: the target is deleted and the snapshot
   is restored whole into a new one, as without `--delta`. As Java's
   restore into a closed index, the delta replaces what the target held:
   a write made to it by name before the block is lost.
"""
import time
import urllib.parse

from plan import META, Refused, marked_mapping, restore_body, snapshot_name, warm_snapshot_name

# What a member's copy failure says when it cannot land a delta.
NO_DELTA = "cannot take this snapshot as a delta"


class DeltaRefused(Refused):
    pass


def q(name):
    return urllib.parse.quote(name, safe="")


def state_of(switch):
    """The target's state, `open` or `close`, or None when there is none."""
    found = switch.api.get(f"/_cluster/state/metadata/{q(switch.target)}", ok=(200, 404))
    return found.get("metadata", {}).get("indices", {}).get(switch.target, {}).get("state")


def refusal(switch):
    """The delta refusal a member reported for one of the target's
    unassigned shards, or None."""
    found = switch.api.get(f"/_cluster/state/routing_table/{q(switch.target)}", ok=(200, 404))
    shards = found.get("routing_table", {}).get("indices", {}).get(switch.target, {}).get("shards", {})
    for copies in shards.values():
        for copy in copies:
            text = str((copy.get("unassigned_info") or {}).get("details", ""))
            if NO_DELTA in text:
                return text
    return None


def warm_target(switch, src, step):
    """Step 1: restores the warm snapshot as the target, unblocked, and
    records it. Answers whether there is a warm target to land a delta on."""
    uuid = src["settings"]["index.uuid"]
    name = warm_snapshot_name(switch.src, uuid)
    switch.snapshot(name)
    repo = q(switch.args.snapshot_repo)
    switch.api.call("POST", f"/_snapshot/{repo}/{q(name)}/_restore", restore_body(src, switch.src, switch.target))
    switch.ours_made = True
    try:
        switch.restored()
        mapping = marked_mapping(src, switch.src, uuid, switch.args.dynamic, False)
        # Marked warm: the restore under the block is still owed.
        mapping["_meta"][META]["warm"] = True
        switch.api.call("PUT", f"/{q(switch.target)}/_mapping", mapping)
    except Refused as e:
        switch.api.call("DELETE", f"/{q(switch.target)}", ok=(200, 404))
        step(f"warm target not made ({e}); the copy under the block will be whole")
        return False
    step(f"{switch.target} restored from the warm snapshot before the block")
    # Closed now, not under the block: a member closing a shard its writer
    # just opened publishes it in full first, which takes long on a big one.
    switch.api.call("POST", f"/{q(switch.target)}/_close", timeout=600)
    step(f"{switch.target} closed until the delta")
    return True


def land_delta(switch, src, was_blocked, step):
    """Step 2, under the block: the target is closed and the snapshot of
    the blocked source restored into it, then waited for and recorded as
    `restore` records a restore. Step 3 on a refused delta. With no warm
    target (none made, or a refused delta deleted it), or one already
    recorded, it is `restore`."""
    name = snapshot_name(switch.src, src["settings"]["index.uuid"])
    if switch.unrecorded(name, src) and switch.taken(name) is None:
        # A warm restore an earlier run did not record: `restore` drops it.
        return switch.restore(src, was_blocked)
    if switch.unrecorded(name, src):
        # An earlier run started this restore: the target holds the
        # snapshot's mapping until it is recorded.
        if not switch.args.resume:
            raise Refused(f"{switch.target} exists from an earlier run: pass --resume or --rollback")
        was_blocked = switch.was_blocked(name, was_blocked)
        started = time.monotonic()
        step(f"restore of {name} into {switch.target} started by an earlier run, waited for")
    else:
        record = switch.ours(src)
        if not (record or {}).get("warm"):
            return switch.restore(src, was_blocked)
        # A run resumed under its own block: the warm record says the source
        # was writable before it.
        was_blocked = record.get("source_was_blocked", was_blocked)
        switch.snapshot(name, was_blocked)
        was_blocked = switch.was_blocked(name, was_blocked)
        if state_of(switch) == "open":
            switch.api.call("POST", f"/{q(switch.target)}/_close", timeout=300)
            step(f"{switch.target} closed for the delta")
        started = time.monotonic()
        body = restore_body(src, switch.src, switch.target)
        switch.api.call("POST", f"/_snapshot/{q(switch.args.snapshot_repo)}/{q(name)}/_restore", body)
        step(f"restore of {name} into the closed {switch.target} started (delta)")
    try:
        switch.record_restored(src, was_blocked, watch=lambda: refusal(switch))
    except DeltaRefused as e:
        # record_restored deleted the target.
        step(f"delta refused by a member ({e}); restoring {name} whole into a new {switch.target}")
        return switch.restore(src, was_blocked)
    step(f"delta landed in {time.monotonic() - started:.1f} s")
