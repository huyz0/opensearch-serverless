#!/usr/bin/env python3
"""Moves a stock index to a `hybrid` or `ebs` index on the Rust members of a
stock OpenSearch cluster, then points its aliases at it (ADR 0218 section 4,
docs/specs/stock-switch). plan.py holds the decisions, this file the calls.

  switch.py --url http://java-node:9200 SOURCE [--storage hybrid|ebs] [--target NAME]
            [--via reindex|snapshot] [--dynamic strict|false]
            [--replace-source] [--snapshot-repo REPO] [--warm | --delta]
            [--stop-before-flip] [--resume] [--rollback] [--sample 200]
            [--open-timeout 120]

Steps, each printed as it ends, through the REST API of one Java node:

1. preflight: what the target cannot keep is refused by name before any
   write (plan.refusals, plan.plan_refusals), and so is an index template
   that matches the target's name;
2. creates the target: the source's mapping, analysis, shard count and
   routing shards, marked `hybrid` (`auto_expand_replicas: 0-all`), and
   waits for it to open on a member; checks every alias filter against it;
3. blocks writes on the source (`_block/write`, which waits for writes in
   flight), then refreshes and flushes it;
4. copies with stock `_reindex` as a task (`op_type: create`, `_routing`
   kept), then sets the source's ingest pipelines on the target;
5. checks the target holds what the source holds: the counts, and a random
   sample of documents read back by id and compared as JSON;
6. moves every alias of the source to the target in one `_aliases` call,
   filters, routings, `is_write_index` and `is_hidden` kept; with
   `--replace-source` it first snapshots the source into `--snapshot-repo`,
   and the same call deletes the source and adds an alias of its name to
   the target, so clients of the bare name follow too.

`--via snapshot` (with `--snapshot-repo`) replaces steps 2 and 4: after
the block it snapshots the source into the repository and restores the
snapshot as the target with stock `_restore`, renamed and marked
`hybrid`; the member the primary lands on copies the shard's files from
the repository into its bucket before it starts it. Every source setting
is kept but its blocks and allocation filters, and the mapping is the
source's, `_meta.serverless_switch` and `--dynamic` added once it opens.
Index templates do not apply to a restore. The members must read the
repository: it sits under their `serverless.snapshots.stock.fs_roots` or
`s3_roots`. With `--warm`, a first snapshot is taken before the block, so
the one taken under it is incremental and the block lasts for the files
written since plus the restore; the first is deleted after the flip, or
by `--rollback`. With `--delta` (delta.py) the warm snapshot is also
restored as the target before the block, and under it the target is
closed and the blocked snapshot restored into it: members copy only the
files written since, and a refused delta is restored whole. With either,
catch-up snapshots are taken after the warm one, still before the block,
until one takes at most `--catch-up-seconds` (or stops getting faster, or
`--catch-up-rounds` are taken), so the snapshot under the block copies
only what the last of them missed; they are deleted with the warm one.

`--storage ebs` makes an `ebs` target (segments on the members' disks,
writes on their quorum log) and copies with `_reindex` only: a snapshot
restores only into a hybrid index. Its preflight also applies the members'
zone rule (Rust nodes serving ebs in three zones, the cluster's awareness
naming `zone`), which a create through a Java node skips; it waits for
every copy to open, makes one probe write before the block, and before the
flip waits until every copy counts what the source does.

Writes through the alias are refused (403, `cluster_block_exception`) from
step 3 until step 6; a run that stops in between says so. The source is
left read-only unless replaced; a rollback after step 6 is a reindex the
other way, which this does not do.

`--resume` reuses a target this tool made from this incarnation of the
source (its mapping's `_meta.serverless_switch` names it), follows a
reindex task still running, and skips a copy found whole; a source that
was writable since is copied again into a new target. `--rollback` before
step 6 cancels the reindex and waits for it, deletes the target and lifts
the block if this tool set it.
"""
import argparse
import base64
import json
import sys
from pathlib import Path
import time
import urllib.error
import urllib.parse
import urllib.request

sys.path.insert(0, str(Path(__file__).resolve().parent))
from plan import (AFTER_COPY, META, REINDEX, Refused, alias_actions, catch_up_done,  # noqa: E402
                  catch_up_snapshot_name, differences, ebs_fragile, ebs_refusals, marked_mapping, plan_refusals,
                  refusals, restore_body, snapshot_name, target_body, templates_matching, warm_snapshot_name)
from delta import DeltaRefused, land_delta, warm_target  # noqa: E402


class Api:
    def __init__(self, url, user):
        self.url = url.rstrip("/")
        self.headers = {"Content-Type": "application/json"}
        if user:
            self.headers["Authorization"] = "Basic " + base64.b64encode(user.encode()).decode()
        self.opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def call(self, method, path, body=None, ok=(200, 201), timeout=60):
        data = None if body is None else json.dumps(body).encode()
        req = urllib.request.Request(self.url + path, data=data, method=method, headers=self.headers)
        try:
            with self.opener.open(req, timeout=timeout) as resp:
                status, raw = resp.status, resp.read()
        except urllib.error.HTTPError as e:
            status, raw = e.code, e.read()
        except OSError as e:
            raise Refused(f"{method} {path}: {e}") from e
        try:
            answer = json.loads(raw) if raw else {}
        except ValueError as e:
            raise Refused(f"{method} {path}: {status}, not JSON: {raw[:200]!r}") from e
        if status not in ok:
            raise Refused(f"{method} {path}: {status} {json.dumps(answer)[:600]}")
        return status, answer

    def get(self, path, ok=(200,)):
        return self.call("GET", path, ok=ok)[1]


def step(what):
    print(f"switch: {what}", flush=True)


def q(name):
    return urllib.parse.quote(name, safe="")


def blocked(settings):
    return str(settings.get("index.blocks.write", "false")).lower() == "true"


class Switch:
    def __init__(self, api, args):
        self.api, self.args = api, args
        self.src = args.source
        self.target = args.target or f"{args.source}-{args.storage}"
        self.ours_made = False

    def read_source(self):
        found = self.api.get(f"/{q(self.src)}?flat_settings=true", ok=(200, 404))
        if self.src not in found:
            raise Refused(f"{self.src}: no such index (an alias or pattern is not a source)")
        meta = self.api.get(f"/_cluster/state/metadata/{q(self.src)}")["metadata"]["indices"][self.src]
        return found[self.src], meta

    def ours(self, src):
        """The target's switch record when this tool made it from this
        incarnation of the source; None when there is no target."""
        found = self.api.get(f"/{q(self.target)}", ok=(200, 404))
        if self.target not in found:
            return None
        record = found[self.target].get("mappings", {}).get("_meta", {}).get(META)
        if not record or record.get("from") != self.src or record.get("from_uuid") != src["settings"]["index.uuid"]:
            raise Refused(f"{self.target} exists and was not made from this {self.src} by this tool")
        storage = record.get("storage", "hybrid")
        if storage != self.args.storage:
            raise Refused(f"{self.target} was made by an earlier run with --storage {storage}: pass it again")
        return record

    def other_run(self, src):
        """Refuses when, by default names, an earlier run of this source
        made a target with the other storage: rerun with that one."""
        if self.args.target:
            return
        other = "ebs" if self.args.storage == "hybrid" else "hybrid"
        name = f"{self.src}-{other}"
        found = self.api.get(f"/{q(name)}", ok=(200, 404))
        record = found.get(name, {}).get("mappings", {}).get("_meta", {}).get(META) if name in found else None
        if record and record.get("from") == self.src and record.get("from_uuid") == src["settings"]["index.uuid"]:
            raise Refused(f"an earlier run made {name} from {self.src} with --storage {other}: "
                          f"pass --storage {other} (to --resume or --rollback)")

    def preflight(self):
        src, state = self.read_source()
        plugins = {p["component"] for p in self.api.get("/_cat/plugins?format=json")}
        attrs = self.api.get("/_cat/nodeattrs?format=json&h=node,ip,port,attr,value")
        a = self.args
        members = [r["node"] for r in attrs if r["attr"] == f"oss_storage_{a.storage}" and r["value"] == "true"]
        why = refusals(self.src, src, state, plugins, members, a.dynamic, a.storage)
        why += plan_refusals(src, a.dynamic, a.replace_source, a.snapshot_repo, a.stop_before_flip, a.via,
                             a.warm or a.delta, a.storage)
        if a.storage == "ebs" and members:
            # The members' own rule; a create through a Java node skips it.
            cluster = self.api.get("/_cluster/settings?flat_settings=true")
            why += ebs_refusals(attrs, cluster)
            fragile = ebs_fragile(attrs, cluster)
            if fragile and not why:
                step(f"warning: {fragile}")
        templates = [] if a.via == "snapshot" else templates_matching(
            self.target, self.api.get("/_index_template", ok=(200, 404)), self.api.get("/_template", ok=(200, 404)))
        if templates:
            why.append(f"index templates {templates} match {self.target} and would change it (pass --target)")
        if why:
            raise Refused(f"{self.src} cannot be moved: " + "; ".join(why))
        step(f"preflight passed ({len(members)} {a.storage} member(s): {', '.join(members)})")
        return src, state

    def create(self, src, state):
        if self.ours(src) is not None:
            if not self.args.resume:
                raise Refused(f"{self.target} exists from an earlier run: pass --resume or --rollback")
            if blocked(src["settings"]):
                step(f"target {self.target} exists, reused")
                return
            # Unblocked: nothing was copied, or writes reached the source
            # since; either way the copy starts again.
            self.api.call("DELETE", f"/{q(self.target)}")
            step(f"target {self.target} of an earlier run deleted: {self.src} was writable since")
        body, dropped = target_body(src, state, self.src, src["settings"]["index.uuid"], self.args.dynamic,
                                    blocked(src["settings"]), self.args.storage)
        if dropped:
            step("source settings not carried: " + ", ".join(dropped))
        self.api.call("PUT", f"/{q(self.target)}?wait_for_active_shards=0", body)
        self.ours_made = True
        if self.flipped():
            raise Refused(f"{self.target} was created with aliases it was not given")
        step(f"target {self.target} created")

    def opened(self):
        # An ebs index's copies are its durability: every one is waited for.
        want = ("green",) if self.args.storage == "ebs" else ("green", "yellow")
        deadline = time.monotonic() + self.args.open_timeout
        while time.monotonic() < deadline:
            health = self.api.get(f"/_cluster/health/{q(self.target)}?wait_for_status={want[-1]}&timeout=5s",
                                  ok=(200, 408))
            if health.get("status") in want and not health.get("initializing_shards"):
                return
            time.sleep(1)
        if self.args.storage == "ebs":
            # No body: the first unassigned copy, often a replica.
            why = self.api.call("GET", "/_cluster/allocation/explain", ok=(200, 400))[1]
            raise Refused(f"not every copy of {self.target} opened within {self.args.open_timeout} s (an ebs index"
                          " waits for green): " + json.dumps(why.get("unassigned_info") or why)[:600])
        why = self.api.call("GET", "/_cluster/allocation/explain",
                            {"index": self.target, "shard": 0, "primary": True}, ok=(200, 400))[1]
        raise Refused(f"{self.target} did not open on a member within {self.args.open_timeout} s: "
                      + json.dumps(why.get("unassigned_info") or why.get("allocate_explanation") or why)[:600])

    def probe(self, src):
        """On an ebs target this run made, before the block: one write,
        refresh and delete, so a first write or publish that fails (holders
        not ready, too few zones) fails here, not under the block. The id
        and routing are fixed by the source's incarnation, so a run that
        died between the write and the delete leaves its probe to the next
        run's delete."""
        if self.args.storage != "ebs":
            return
        probe = f"serverless-switch-probe-{src['settings']['index.uuid']}"
        doc = f"/{q(self.target)}/_doc/{q(probe)}?routing={q(probe)}&refresh=true"
        deadline = time.monotonic() + self.args.open_timeout
        # Members that just started may refuse writes as unavailable until
        # they know their peers: that passes, anything else fails at once.
        for method, body, ok in (("PUT", {}, (200, 201)), ("DELETE", None, (200, 404))):
            while True:
                try:
                    status, answer = self.api.call(method, doc, body, ok=ok + (429, 503))
                except Refused as e:
                    raise Refused(f"{self.target} does not take writes: {e}") from e
                if status in ok:
                    break
                if time.monotonic() > deadline:
                    raise Refused(f"{self.target} does not take writes after {self.args.open_timeout} s: "
                                  f"{status} {json.dumps(answer)[:400]}")
                time.sleep(2)
        step(f"{self.target} took a probe write, published and deleted it")

    def copies_caught_up(self):
        """On an ebs target, before the flip: every copy of every shard is
        started and counts what the source's shard does. A replica re-reads
        the commit at its refresh interval, at most every 30 s (also at
        -1), so this waits up to --copies-timeout."""
        if self.args.storage != "ebs":
            return
        deadline = time.monotonic() + self.args.copies_timeout
        have = {}
        while True:
            behind = []
            rows = self.api.get(f"/_cat/shards/{q(self.target)}?format=json&h=shard,prirep,node,state")
            for row in rows:
                shard = row["shard"]
                if row.get("state") != "STARTED":
                    behind.append(f"[{shard}] {row.get('state')} on {row.get('node')}")
                    continue
                if shard not in have:
                    have[shard] = self.api.get(f"/{q(self.src)}/_count?preference=_shards:{shard}")["count"]
                on = q(f"_shards:{shard}|_only_nodes:{row['node']}")
                # 400: the copy moved since the rows were read.
                status, got = self.api.call("GET", f"/{q(self.target)}/_count?preference={on}", ok=(200, 400))
                if status != 200 or got["count"] != have[shard]:
                    behind.append(f"[{shard}] on {row['node']}: {got.get('count')} of {have[shard]}")
            if rows and not behind:
                step(f"every copy of {self.target} counts what {self.src} does")
                return
            if time.monotonic() > deadline:
                raise Refused(f"copies of {self.target} behind after {self.args.copies_timeout} s: "
                              + ", ".join(behind[:5]))
            time.sleep(2)

    def check_filters(self, aliases):
        for alias, spec in sorted(aliases.items()):
            if "filter" in spec:
                self.api.call("POST", f"/{q(self.target)}/_count?preference=_primary", {"query": spec["filter"]})
        if any("filter" in s for s in aliases.values()):
            step("every alias filter runs on the target")

    def block(self):
        self.api.call("PUT", f"/{q(self.src)}/_block/write")
        self.api.call("POST", f"/{q(self.src)}/_refresh")
        self.api.call("POST", f"/{q(self.src)}/_flush")
        step(f"writes to {self.src} blocked, refreshed, flushed")

    def running_task(self):
        tasks = self.api.get(f"/_tasks?actions={REINDEX}&detailed=true")
        want = f"reindex from [{self.src}] to [{self.target}]"
        for node in tasks.get("nodes", {}).values():
            for tid, task in node.get("tasks", {}).items():
                if task.get("description", "").startswith(want) and not task.get("parent_task_id"):
                    return tid
        return None

    def copy(self):
        tid = self.running_task()
        if tid:
            step(f"reindex task {tid} still running, followed")
        else:
            # `create`: a resumed copy adds what is missing and never
            # overwrites, and nothing else can create the target.
            body = {"source": {"index": self.src, "size": 1000}, "conflicts": "proceed",
                    "dest": {"index": self.target, "op_type": "create"}}
            tid = self.api.call("POST", "/_reindex?wait_for_completion=false&refresh=true", body)[1]["task"]
            step(f"reindex task {tid} started")
        while True:
            task = self.api.get(f"/_tasks/{tid}")
            if task.get("completed"):
                break
            status = task.get("task", {}).get("status", {})
            step(f"reindex {status.get('created', 0) + status.get('version_conflicts', 0)}/{status.get('total', '?')}")
            time.sleep(2)
        if task.get("error"):
            raise Refused(f"reindex failed: {json.dumps(task['error'])[:600]}")
        answer = task.get("response", {})
        failures = answer.get("failures") or []
        if failures and all(f.get("status") == 503 for f in failures):
            hint = " (a member or a zone down?)" if self.args.storage == "ebs" else ""
            raise Refused(f"the target was unavailable during the copy{hint}, which may pass:"
                          f" {json.dumps(failures[:3])[:600]}")
        if failures:
            raise Refused(f"reindex failures: {json.dumps(failures[:3])[:600]}")
        step(f"reindex done: {answer.get('created', 0)} created, {answer.get('version_conflicts', 0)} already there")

    def verify(self, quiet=False):
        self.api.call("POST", f"/{q(self.target)}/_refresh")
        have = self.api.get(f"/{q(self.src)}/_count")["count"]
        got = self.api.get(f"/{q(self.target)}/_count?preference=_primary")["count"]
        if have != got:
            raise Refused(f"{self.target} holds {got} documents, {self.src} {have}")
        size = min(self.args.sample, have)
        if size:
            hits = self.api.call("POST", f"/{q(self.src)}/_search", {
                "size": size, "query": {"function_score": {"random_score": {"seed": int(time.time()), "field": "_seq_no"}}},
            })[1]["hits"]["hits"]
            ids = [{"_id": h["_id"], **({"routing": h["_routing"]} if "_routing" in h else {})} for h in hits]
            docs = self.api.call("POST", f"/{q(self.target)}/_mget?preference=_primary", {"docs": ids})[1]["docs"]
            bad = differences(hits, docs)
            if bad:
                raise Refused(f"{len(bad)} sampled documents differ on the target, e.g. {bad[:5]}")
        if not quiet:
            step(f"verified: {got} documents, {size} sampled equal")

    def copied(self):
        """True when a resumed run finds the copy whole already."""
        if self.running_task() or not self.args.resume:
            return False
        try:
            self.verify(quiet=True)
        except Refused:
            return False
        step("the copy of an earlier run is whole, not copied again")
        return True

    def after_copy(self, src):
        kept = {k: v for k, v in src["settings"].items() if k in AFTER_COPY}
        if kept:
            self.api.call("PUT", f"/{q(self.target)}/_settings", kept)
            step(f"set on the target after the copy: {', '.join(sorted(kept))}")

    def taken(self, name):
        """The snapshot `name` in the repository, or None."""
        found = self.api.get(f"/_snapshot/{q(self.args.snapshot_repo)}/{q(name)}", ok=(200, 404))
        return (found.get("snapshots") or [None])[0]

    def snapshot(self, name=None, was_blocked=None):
        """Takes a snapshot of the source; a named one a run of this source
        incarnation took whole is reused. `was_blocked` is kept in its
        metadata, for a run that stops before it records the target."""
        name = name or f"switch-{self.src}-{int(time.time())}".lower()
        repo = q(self.args.snapshot_repo)
        found = self.taken(name)
        if found and found.get("state") == "SUCCESS":
            step(f"{self.src} snapshot {self.args.snapshot_repo}/{name} of an earlier run reused")
            return name
        if found and found.get("state") == "IN_PROGRESS":
            raise Refused(f"snapshot {name} is still being taken (another run?): wait for it, then rerun")
        if found:
            self.api.call("DELETE", f"/_snapshot/{repo}/{q(name)}")
        body = {"indices": self.src, "include_global_state": False}
        if was_blocked is not None:
            body["metadata"] = {META: {"source_was_blocked": was_blocked}}
        answer = self.api.call("PUT", f"/_snapshot/{repo}/{q(name)}?wait_for_completion=true",
                               body, timeout=3600)[1].get("snapshot", {})
        if answer.get("state") != "SUCCESS" or self.src not in answer.get("indices", []):
            raise Refused(f"snapshot {name} of {self.src}: {json.dumps(answer)[:400]}")
        step(f"{self.src} snapshot {self.args.snapshot_repo}/{name} taken")
        return name

    def warm(self, src):
        """`--warm`: snapshots the still writable source, so the snapshot
        taken under the block copies only what was written since. One an
        earlier run took is reused: it only seeds the second."""
        if not self.args.warm or blocked(src["settings"]):
            return
        # fresh_start has dropped any target of an earlier run by now.
        self.snapshot(warm_snapshot_name(self.src, src["settings"]["index.uuid"]))

    def catch_up(self, src):
        """`--warm` or `--delta` on a writable source: snapshots it again,
        unblocked, until a snapshot is about as quick as the one under the
        block will be, so that one copies only what the last few seconds
        wrote. Each is incremental over the last; the newest is kept until
        the snapshot under the block is taken, the one before it dropped.
        They only make the block shorter: a failed one warns and the switch
        goes on to the block, whose snapshot then copies more."""
        if not (self.args.warm or self.args.delta) or self.args.catch_up_rounds <= 0 or blocked(src["settings"]):
            return
        try:
            self.catch_up_rounds(src["settings"]["index.uuid"])
        except Refused as e:
            step(f"catch-up snapshots stopped, the block's snapshot copies the rest: {e}")

    def catch_up_rounds(self, uuid):
        """The catch-up loop: an earlier run's catch-ups are dropped first,
        never reused."""
        for k in range(2):
            self.drop_snapshot(catch_up_snapshot_name(self.src, uuid, k))
        previous, n = None, 0
        while True:
            name = catch_up_snapshot_name(self.src, uuid, n)
            started = time.monotonic()
            self.snapshot(name)
            seconds = time.monotonic() - started
            n += 1
            if n > 1:
                self.drop_snapshot(catch_up_snapshot_name(self.src, uuid, n - 2))
            done = catch_up_done(seconds, previous, n, self.args.catch_up_seconds, self.args.catch_up_rounds)
            if done:
                step(f"catch-up snapshots done: {done}")
                return
            previous = seconds

    def drop_snapshot(self, name):
        """Deletes the snapshot `name` if it is there; its blobs a later
        snapshot holds stay. One still being taken (another run?) is left
        alone and refused, as `snapshot` refuses it."""
        found = self.taken(name)
        if found and found.get("state") == "IN_PROGRESS":
            raise Refused(f"snapshot {name} is still being taken (another run?): wait for it, then rerun")
        if found is not None:
            self.api.call("DELETE", f"/_snapshot/{q(self.args.snapshot_repo)}/{q(name)}", ok=(200, 404),
                          timeout=600)

    def drop_warm(self, uuid):
        """Deletes the `--warm` snapshot of this source incarnation, if any:
        the blobs the later snapshot reuses stay. A failure only warns: the
        snapshot is left for the next run or by hand."""
        for n in range(2):
            try:
                self.drop_snapshot(catch_up_snapshot_name(self.src, uuid, n))
            except Refused as e:
                step(f"catch-up snapshot not deleted, delete it by hand: {e}")
        name = warm_snapshot_name(self.src, uuid)
        try:
            if self.taken(name) is not None:
                self.api.call("DELETE", f"/_snapshot/{q(self.args.snapshot_repo)}/{q(name)}", ok=(200, 404),
                              timeout=600)
                step(f"warm snapshot {name} deleted")
        except Refused as e:
            step(f"warm snapshot {name} not deleted, delete it by hand: {e}")

    def was_blocked(self, name, default):
        """Whether the source was blocked before the run that took `name`."""
        found = self.taken(name) or {}
        return bool(found.get("metadata", {}).get(META, {}).get("source_was_blocked", default))

    def fresh_start(self, src):
        """A writable source may have taken writes since an earlier run:
        its snapshot and target are dropped, and the copy starts again."""
        if blocked(src["settings"]):
            return
        name = snapshot_name(self.src, src["settings"]["index.uuid"])
        if self.unrecorded(name, src) or self.ours(src) is not None:
            if not self.args.resume:
                raise Refused(f"{self.target} exists from an earlier run: pass --resume or --rollback")
            self.api.call("DELETE", f"/{q(self.target)}")
            step(f"target {self.target} of an earlier run deleted: {self.src} was writable since")
        found = self.taken(name)
        if found and found.get("state") == "IN_PROGRESS":
            raise Refused(f"snapshot {name} is still being taken (another run?): wait for it, then rerun")
        if found:
            self.api.call("DELETE", f"/_snapshot/{q(self.args.snapshot_repo)}/{q(name)}")
            step(f"snapshot {name} of an earlier run deleted: {self.src} was writable since")

    def restore(self, src, was_blocked):
        """Makes the target from a snapshot of the blocked source, then
        records it as this tool's: the `--via snapshot` copy."""
        uuid = src["settings"]["index.uuid"]
        name = snapshot_name(self.src, uuid)
        if self.unrecorded(name, src) and self.taken(name) is None:
            # A `--delta` warm target an earlier run did not record: only
            # the warm snapshot is there, so it holds none of the block's.
            if not self.args.resume:
                raise Refused(f"{self.target} exists from an earlier run: pass --resume or --rollback")
            self.api.call("DELETE", f"/{q(self.target)}")
            step(f"unrecorded warm target {self.target} of an earlier run deleted")
        if self.unrecorded(name, src):
            if not self.args.resume:
                raise Refused(f"{self.target} exists from an earlier run: pass --resume or --rollback")
            was_blocked = self.was_blocked(name, was_blocked)
            step(f"target {self.target} restored by an earlier run, not recorded yet")
        elif self.ours(src) is not None:
            if not self.args.resume:
                raise Refused(f"{self.target} exists from an earlier run: pass --resume or --rollback")
            self.restored()
            step(f"target {self.target} exists, reused")
            return
        else:
            self.snapshot(name, was_blocked)
            was_blocked = self.was_blocked(name, was_blocked)
            body = restore_body(src, self.src, self.target)
            self.api.call("POST", f"/_snapshot/{q(self.args.snapshot_repo)}/{q(name)}/_restore", body)
            step(f"restore of {name} into {self.target} started"
                 + (f", leaving out {', '.join(body['ignore_index_settings'])}"
                    if body["ignore_index_settings"] else ""))
        self.record_restored(src, was_blocked)

    def record_restored(self, src, was_blocked, watch=None):
        """Waits for the restore into the target (`restored`, given `watch`)
        and records the target as this tool's; on a refusal the target,
        not recorded yet, is deleted."""
        uuid = src["settings"]["index.uuid"]
        self.ours_made = True
        try:
            self.restored(watch)
            mapping = marked_mapping(src, self.src, uuid, self.args.dynamic, was_blocked)
            self.api.call("PUT", f"/{q(self.target)}/_mapping", mapping)
        except Refused:
            # Not recorded yet, so no later run could tell it is this tool's.
            # Nothing copies: `restored` gives up only once no shard does.
            self.api.call("DELETE", f"/{q(self.target)}", ok=(200, 404))
            step(f"{self.target} deleted")
            raise
        step(f"{self.target} restored on a member and recorded")

    def restored(self, watch=None):
        """Waits while the target's copies start; refused once a shard has
        been unassigned and none initializing for --open-timeout seconds,
        as when the restore failed. A copy that takes long is waited for.
        `watch`, asked while a shard is unassigned, names a failure that
        refuses at once (`DeltaRefused`)."""
        idle = time.monotonic()
        while True:
            health = self.api.get(f"/_cluster/health/{q(self.target)}?timeout=5s", ok=(200, 408))
            if health.get("initializing_shards"):
                idle = time.monotonic()
            elif health.get("status") in ("green", "yellow") and not health.get("unassigned_shards"):
                return
            elif watch and health.get("unassigned_shards") and (why := watch()):
                raise DeltaRefused(why[:400])
            elif time.monotonic() - idle > self.args.open_timeout:
                why = self.api.call("GET", "/_cluster/allocation/explain",
                                    {"index": self.target, "shard": 0, "primary": True}, ok=(200, 400))[1]
                raise Refused(f"{self.target} has unassigned shards and none restoring for "
                              f"{self.args.open_timeout} s: "
                              + json.dumps(why.get("unassigned_info") or why.get("allocate_explanation")
                                           or why)[:600])
            time.sleep(1)

    def unrecorded(self, name, src):
        """True when the target is a restore of this source an earlier run
        started and did not record: this source incarnation's snapshot
        `name` is in the repository, and the target was named as the source
        was (a restore keeps the source's `index.provided_name`)."""
        found = self.api.get(f"/{q(self.target)}?flat_settings=true", ok=(200, 404)).get(self.target)
        if not found or found.get("mappings", {}).get("_meta", {}).get(META):
            return False
        provided = found.get("settings", {}).get("index.provided_name")
        theirs = src["settings"].get("index.provided_name", self.src)
        if provided != theirs:
            return False
        # Or a `--delta` warm restore not recorded yet: only its snapshot.
        warm = warm_snapshot_name(self.src, src["settings"]["index.uuid"])
        return self.taken(name) is not None or self.taken(warm) is not None

    def flip(self):
        aliases = self.read_source()[0].get("aliases", {})
        self.check_filters(aliases)
        if self.args.replace_source and self.args.via != "snapshot":
            self.snapshot()
        self.api.call("POST", "/_aliases", alias_actions(self.src, self.target, aliases, self.args.replace_source))
        moved = sorted(aliases) + ([self.src] if self.args.replace_source else [])
        step(f"aliases moved to {self.target}: {', '.join(moved)}")

    def flipped(self):
        """True once the target has an alias: writes may have reached it, so
        nothing may copy over it again."""
        found = self.api.get(f"/{q(self.target)}/_alias", ok=(200, 404))
        return bool(found.get(self.target, {}).get("aliases"))

    def rollback(self):
        src, _ = self.read_source()
        self.other_run(src)
        name = snapshot_name(self.src, src["settings"]["index.uuid"])
        if self.args.snapshot_repo and self.unrecorded(name, src):
            # The run stopped before it recorded the target: the snapshot
            # it took says whether the source was blocked before it.
            record = {"source_was_blocked": self.was_blocked(name, False)}
        else:
            record = self.ours(src)
        if self.args.snapshot_repo:
            self.drop_warm(src["settings"]["index.uuid"])
        if record is None:
            raise Refused(f"{self.target} does not exist: nothing to roll back")
        task = self.running_task()
        if task:
            # Waited for, so no bulk of it lands after the delete.
            self.api.call("POST", f"/_tasks/{task}/_cancel?wait_for_completion=true", timeout=600)
        self.api.call("DELETE", f"/{q(self.target)}")
        if self.api.get(f"/{q(self.target)}", ok=(200, 404)).get(self.target):
            raise Refused(f"{self.target} still exists after its delete")
        if not record.get("source_was_blocked"):
            self.api.call("PUT", f"/{q(self.src)}/_settings", {"index.blocks.write": None})
        step(f"rolled back: {self.target} deleted, {self.src} writable")

    def run(self):
        if (self.args.resume or self.args.rollback) and self.flipped():
            raise Refused(f"{self.target} already has aliases: the switch is done"
                          + (", and a rollback is a reindex the other way" if self.args.rollback else ""))
        if self.args.rollback:
            return self.rollback()
        src, state = self.preflight()
        self.other_run(src)
        if self.args.via == "snapshot":
            return self.run_snapshot(src)
        self.create(src, state)
        try:
            self.opened()
            step(f"{self.target} open on a member")
            self.check_filters(src.get("aliases", {}))
            if self.ours_made:
                self.probe(src)
        except Refused:
            if self.ours_made:
                self.api.call("DELETE", f"/{q(self.target)}", ok=(200, 404))
                step(f"{self.target} deleted")
            raise
        self.block()
        try:
            if not self.copied():
                self.copy()
                self.verify()
            self.after_copy(src)
            self.copies_caught_up()
            if self.args.stop_before_flip:
                step("stopped before the flip: rerun with --resume to flip, or --rollback")
                return
            self.flip()
        except Refused as e:
            raise Refused(f"{e}\nwrites to {self.src} are blocked: rerun with --resume, or --rollback") from e
        step(f"done: clients of the aliases now use {self.target}"
             + ("" if self.args.replace_source else f"; {self.src} is kept read-only"))


    def run_snapshot(self, src):
        """`--via snapshot`: block, snapshot, restore, verify, flip."""
        self.fresh_start(src)
        was_blocked = blocked(src["settings"])
        if self.args.delta:
            if not was_blocked:
                # fresh_start has dropped any target of an earlier run.
                warm_target(self, src, step)
        else:
            self.warm(src)
        self.catch_up(src)
        self.block()
        try:
            if self.args.delta:
                land_delta(self, src, was_blocked, step)
            else:
                self.restore(src, was_blocked)
            self.check_filters(src.get("aliases", {}))
            self.verify()
            if self.args.stop_before_flip:
                step("stopped before the flip: rerun with --resume to flip, or --rollback")
                return
            self.flip()
        except Refused as e:
            raise Refused(f"{e}\nwrites to {self.src} are blocked: rerun with --resume, or --rollback") from e
        self.drop_warm(src["settings"]["index.uuid"])
        step(f"done: clients of the aliases now use {self.target}"
             + ("" if self.args.replace_source else f"; {self.src} is kept read-only"))


def main():
    p = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    p.add_argument("source")
    p.add_argument("--url", required=True, help="a Java node's HTTP address")
    p.add_argument("--user", help="name:password for basic auth")
    p.add_argument("--storage", choices=("hybrid", "ebs"), default="hybrid",
                   help="the target's storage mode; ebs copies with --via reindex only")
    p.add_argument("--target", help="the target's name (default SOURCE-hybrid or SOURCE-ebs)")
    p.add_argument("--via", choices=("reindex", "snapshot"), default="reindex",
                   help="copy with _reindex, or snapshot the source and restore it (needs --snapshot-repo)")
    p.add_argument("--dynamic", choices=("strict", "false"), help="the target's dynamic mapping")
    p.add_argument("--replace-source", action="store_true", help="delete the source in the flip, its name an alias")
    p.add_argument("--snapshot-repo", help="the repository a snapshot of the source goes to: before --replace-source"
                   " deletes it, and the copy itself with --via snapshot")
    exclusive = p.add_mutually_exclusive_group()
    exclusive.add_argument("--warm", action="store_true", help="with --via snapshot, snapshot once before the block so the"
                           " snapshot under it is incremental")
    exclusive.add_argument("--delta", action="store_true", help="with --via snapshot, restore a warm snapshot as the target"
                           " before the block, so under it only the files written since are copied")
    p.add_argument("--catch-up-seconds", type=float,
                   help="with --warm or --delta, snapshot again before the block until one takes at most this long"
                   " (default 5)")
    p.add_argument("--catch-up-rounds", type=int,
                   help="with --warm or --delta, the most catch-up snapshots before the block (default 4); 0 takes"
                   " none")
    p.add_argument("--stop-before-flip", action="store_true")
    p.add_argument("--resume", action="store_true")
    p.add_argument("--rollback", action="store_true")
    p.add_argument("--sample", type=int, default=200)
    p.add_argument("--open-timeout", type=int, default=120)
    p.add_argument("--copies-timeout", type=int, default=90,
                   help="with --storage ebs, how long every copy may take to count what the source does")
    args = p.parse_args()
    given = args.catch_up_seconds is not None or args.catch_up_rounds is not None
    if given and not (args.warm or args.delta):
        p.error("--catch-up-seconds and --catch-up-rounds need --warm or --delta")
    args.catch_up_seconds = 5.0 if args.catch_up_seconds is None else args.catch_up_seconds
    args.catch_up_rounds = 4 if args.catch_up_rounds is None else args.catch_up_rounds
    if args.catch_up_seconds < 0 or args.catch_up_rounds < 0:
        p.error("--catch-up-seconds and --catch-up-rounds must not be negative")
    try:
        Switch(Api(args.url, args.user), args).run()
    except Refused as e:
        print(f"switch: refused: {e}", file=sys.stderr)
        sys.exit(2)


if __name__ == "__main__":
    main()
