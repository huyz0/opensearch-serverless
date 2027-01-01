#!/usr/bin/env python3
"""Moves a range of slots from one serverless cluster to another, or calls
a move off (docs/specs/serverless-clusters AC-35). plan.py holds the
decisions, this file the calls.

  move.py --cluster a=http://a:9200 --cluster b=http://b:9200 [--cluster ...]
          --slots LO-HI --to B --remote ALIAS [--user USER:PASS]
          [--stop-before-flip] [--abort] [--wait-seconds 600]
          [--settle-seconds S] [--chunk-slots N]
  move.py --cluster ... --slots LO-HI --to B --retire --from A

Every cluster with an origin is named with `--cluster id=url`, its id as
its `serverless.clusters.self`; a set that differs from the clusters'
`serverless.clusters.origins` is refused. `--remote` is the alias under
which the target reads the source's store (`cluster.remote.<alias>.store.*`).
The move reads every cluster's map first and goes on from the newest: a
cluster one step behind, left so by a run stopped between two writes, is
brought to it before any new epoch is written (one further behind is
refused by its judge, and named). Each new epoch is written first to the
designated cluster, the lowest `--cluster` id as text, then to the target,
the source and the rest; a catch-up to the designated cluster, then the
others by id. So a run stopped anywhere is resumed by running it again.
The designated cluster's judge lets one map stand at an epoch: a run whose
write is refused because another run's map stands (there at its epoch or
later, elsewhere at a later one) reads the maps again and goes on from it
(its step, if still due, is asked again), for up to `--wait-seconds`; a
span another run sent back ends it. So two runs never leave two maps at
one epoch, as long as every map is written through this tool; a map PUT
by hand to another cluster is not fenced. At the flip, a cluster holding
the new epoch forwards requests in the span to the target, which answers
503 until it reads the epoch too.

After each epoch it writes, and before its first listing of a resumed
move, the run waits the longest `serverless.clusters.map_max_age_seconds`
of the clusters (never below twice `serverless.cluster.settings_poll_millis`
and 5 s) and 5 s more (or `--settle-seconds`): past it a node of several
clusters either read the epoch or refuses to create, change or delete any
name the map places (AC-47), so the names listed after the wait are final
but for a create checked before the wait that ends more than 5 s after it.

Steps, each printed as it ends:

1. start: the span moves to the target (`owner>target`); no cluster
   creates a name in it, and the source deletes none, from then on;
2. follow: pages through the names the source holds in the span, each
   with its kind and the names outside the span it reaches (AC-46),
   refuses aliases reaching outside the span and data streams the target
   has no template for (AC-43); the target follows each index and the move
   waits until every follow syncs;
3. freeze (`owner>target!`): writes in the span are answered 503 retry;
   the names the follow listed are read again (AC-48, no LIST; a resumed
   run lists them), each index sealed on the source, then
   landed on the target (a land asked again checks it, so a land whose
   answer was lost is checked before the flip);
4. flip (`target@<gained>`): the target owns the span, gained at the
   freeze this run wrote, or now for a resumed run; creates in the span
   wait out `serverless.clusters.gain_pause_seconds` from the freeze (or
   from the resumed run). The
   source's copies stay until retired. `--stop-before-flip` ends the run
   after the land, writes still answered 503 in the span, for the run to
   be resumed or called off.

The source keeps a record of the move (AC-39, record.py): the run takes
it when it starts or resumes the move, taking it over from the run before
(which is then refused at its next step), and steps it frozen, flipped,
calling off and called off as the map does. A move into a cluster that
holds an open record of a slot of the span past its flip is refused until
that cluster retired its copies.

Calls answering 409 or 503, and calls that reach no node, are asked again
every 2 s for up to `--wait-seconds`; a 429 (a node's budget) is asked
again after a wait doubling from 0.2 s to 30 s (jittered), in the same
deadline, unless it says no retry can admit it (`durability`
`PERMANENT`); any other refusal ends the run. The calls of one step that each name one
index (follow, sync wait, seal, land) run on `--workers` threads at once (4; 1 runs them in
turn), one worker a name; at the first refusal, or an interrupt, calls
not started are dropped and those waiting to ask again stop at once,
while a call in flight ends with its answer.

`--abort` calls the move off from wherever it stands, before the flip: a
frozen span is thawed first (so no flip can follow), then each copy the
target's follows made is dropped, each index on the source is unsealed,
and the span goes back to its owner.

`--chunk-slots N` moves a wide span in chunks of N whole slots, each its
own move with its own record (AC-50, chunks.py): every chunk moves in one
epoch, the span is listed once and each chunk's aliases checked against
the chunk, every index is followed, then each chunk is frozen, landed and
flipped in turn, so a tenant is refused writes only while its own chunk
is frozen. Run again after a stop, each chunk still open goes on as a
plain move; with `--abort`, each is called off.

`--retire --from A`, once the span is the target's, retires A's sealed
copies (AC-37): it pages through the names A holds in the span, skips
names gone already, checks the target holds an index of each name
(`GET _cat/indices/<name>` on it), and asks A to retire each. A answers
409 until `serverless.clusters.retire_hold_seconds` passed since the
span's gained time, naming when: the run sleeps until then and asks
again. Aliases, data streams, indices A holds unsealed and names the
target does not hold are never retired: they are named at the end, and
the run ends refused, so a span that holds them never retires cleanly.
A move the source's own retire job drives (AC-40), or takes over or ends
meanwhile, is left to it: the run waits for its record to end and names
what it left; `--take-from-job` takes the move from the job instead.
"""

import argparse
import base64
import concurrent.futures
import http.client
import json
import random
import sys
import threading
import time
import urllib.error
import urllib.request

import abort
import carry
import chunks
import plan
import record
import retire
from common import LONG, POLL, q, say

SLOTS_KEY = "serverless.clusters.slots"
SELF_KEY = "serverless.clusters.self"
ORIGINS_KEY = "serverless.clusters.origins"
POLL_KEY = "serverless.cluster.settings_poll_millis"
POLL_DEFAULT_MILLIS = 10_000
# Past it since its last read of the settings, a node holding a map creates,
# changes and deletes nothing it places (AC-47).
MAX_AGE_KEY = "serverless.clusters.map_max_age_seconds"
MAX_AGE_DEFAULT = 30
SETTLE_MARGIN = 5.0
# The names one `_kinds` call reads again: a catalog page's worth.
KINDS_PAGE = 1000
RETRIED = (0, 409, 429, 503)
# The first and the longest wait before a call refused 429 is asked again.
BUSY_FIRST_WAIT = 0.2
BUSY_MAX_WAIT = 30.0
# Calls of one step asked at once, by default.
WORKERS = 4
# The most names one post holds: the server's part size.
NAMES_PART = 1000
# How often a post no node answered, or answered 503, is asked again.
NAMES_TRIES = 5


class Cluster:
    def __init__(self, cid, url, user):
        self.id, self.url = cid, url.rstrip("/")
        self.headers = {"Content-Type": "application/json"}
        if user:
            self.headers["Authorization"] = "Basic " + base64.b64encode(user.encode()).decode()
        self.opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def call(self, method, path, body=None, timeout=120):
        """(status, parsed answer or None); status 0 when no node answered."""
        data = None if body is None else json.dumps(body).encode()
        req = urllib.request.Request(self.url + path, data=data, method=method,
                                     headers=self.headers)
        try:
            with self.opener.open(req, timeout=timeout) as resp:
                status, raw = resp.status, resp.read()
        except urllib.error.HTTPError as e:
            status = e.code
            try:
                raw = e.read()
            except (OSError, http.client.HTTPException):
                raw = b""
        except (urllib.error.URLError, OSError, http.client.HTTPException) as e:
            return 0, {"unreached": str(e)}
        try:
            return status, json.loads(raw) if raw else None
        except ValueError:
            return status, {"raw": raw.decode(errors="replace")}

    def must(self, method, path, body=None, ok=(200,)):
        status, answer = self.call(method, path, body)
        if status not in ok:
            raise plan.Refused(f"[{self.id}] {method} {path} answered {status}: {answer}")
        return answer

    def settings(self):
        """The persisted settings, and how long after a map is written every
        node read it or refuses what it would place: the map's age bound,
        never below twice the settings poll and 5 s, in seconds (the node
        refuses a change to the bound while a slot moves)."""
        answer = self.must("GET", "/_cluster/settings?flat_settings=true&include_defaults=true")
        held = answer.get("persistent", {})
        defaults = answer.get("defaults", {})

        def number(key, default):
            try:
                return int(held.get(key) or defaults.get(key))
            except (TypeError, ValueError):
                return default
        poll = number(POLL_KEY, POLL_DEFAULT_MILLIS) / 1000
        return held, fence_seconds(poll, number(MAX_AGE_KEY, MAX_AGE_DEFAULT))


def fence_seconds(poll, max_age):
    """How long after a map is written every node holding one read it or
    refuses what it places: the age bound, never below twice the poll and
    5 s, as a node takes it (AC-47)."""
    return max(max_age, 2 * poll + 5)


def permanent(answer):
    """Whether a refusal says no retry can admit it: a request larger than
    a breaker's whole limit."""
    error = (answer or {}).get("error") if isinstance(answer, dict) else None
    return isinstance(error, dict) and error.get("durability") == "PERMANENT"


class Lost(Exception):
    """Another run's map stands where this run's write was refused."""


class Move:
    def __init__(self, clusters, lo, hi, to, remote, wait, stop_before_flip=False, settle=None,
                 workers=WORKERS):
        self.clusters = clusters
        self.workers = max(1, workers)
        # Set when a step's worker is refused or the run is interrupted:
        # every worker still waiting to ask again stops.
        self.stopping = threading.Event()
        self.stop_before_flip = stop_before_flip
        self.lo, self.hi, self.to, self.remote, self.wait = lo, hi, to, remote, wait
        # Given, or the longest settings poll of any cluster and a margin.
        self.settle_given = settle
        self.settle = settle if settle is not None else MAX_AGE_DEFAULT + SETTLE_MARGIN
        self.frozen_at = None
        self.settled = False
        self.followed = None
        # The names this run's follow listing found, final once the moving
        # epoch settled: the freeze reads them again, not the catalog.
        self.known = None
        # The names outside the span each name reaches, from the last
        # listing: an alias's members, the aliases naming an index.
        self.outside = {}
        self.separator = "_"
        self.losses = 0
        self.run_id = record.new_run()
        # (source, id) of the move's record this run took.
        self.record = None
        self.pages = 0
        # --take-from-job: a retire takes the move from the source's job.
        self.take_from_job = False
        # How far the span went in this run, so a span sent back by another
        # run ends it instead of being moved again.
        self.reached = 0

    def read(self):
        """The newest map, every cluster brought to it."""
        texts, polls = {}, []
        for c in self.clusters.values():
            held, poll = c.settings()
            polls.append(poll)
            if held.get(SELF_KEY) != c.id:
                raise plan.Refused(f"[{c.url}] is cluster [{held.get(SELF_KEY)}], not [{c.id}]")
            ids = plan.origin_ids(held.get(ORIGINS_KEY) or "")
            if ids != set(self.clusters):
                raise plan.Refused(f"[{c.id}] names clusters {sorted(ids)} in its origins; "
                                   f"--cluster names {sorted(self.clusters)}")
            texts[c.id] = held.get(SLOTS_KEY)
        if self.settle_given is None:
            self.settle = max(polls) + SETTLE_MARGIN
        current, behind = plan.current(texts)
        for cid in behind:
            self.put_map(cid, current)
            say(f"caught up [{cid}] to epoch {current.epoch}")
        self.separator = current.separator
        return current

    def put_map(self, cid, slot_map):
        """Writes `slot_map` to cluster `cid`. Lost when another run's map
        stands there: on the designated cluster, another map at that epoch
        or a later one (its judge lets one map stand at an epoch); on any
        other, a later epoch, which went through the designated cluster
        after this run's."""
        cluster = self.clusters[cid]
        status, answer = cluster.call("PUT", "/_cluster/settings",
                                      {"persistent": {SLOTS_KEY: slot_map.text()}})
        if status == 200:
            return
        if status == 0:
            raise plan.Refused(f"[{cid}] PUT /_cluster/settings reached no node: {answer}")
        held, _ = cluster.settings()
        text = held.get(SLOTS_KEY)
        if text and text != slot_map.text():
            epoch = plan.parse(text).epoch
            first = cid == plan.designated(self.clusters)
            if epoch > slot_map.epoch or (first and epoch == slot_map.epoch):
                raise Lost(f"[{cid}] holds epoch {epoch}: {text}")
        raise plan.Refused(f"[{cid}] PUT /_cluster/settings answered {status}: {answer}")

    def lost(self, why):
        """Notes a write lost to another run, which the caller answers by
        reading the maps again; Refused past --wait-seconds of losses."""
        self.losses += 1
        if self.losses * POLL > self.wait:
            raise plan.Refused(f"lost {self.losses} map writes to other runs: {why}")
        say(f"another run wrote first ({why}); reading the maps again")
        time.sleep(POLL)

    def read_won(self):
        """`read`, asked again while another run wins the catch-up."""
        while True:
            try:
                return self.read()
            except Lost as e:
                self.known = self.followed = None
                self.lost(e)

    def write(self, next_map, source):
        for cid in plan.write_order(self.clusters, source, self.to):
            self.put_map(cid, next_map)
        say(f"epoch {next_map.epoch}: {next_map.text()}")
        time.sleep(self.settle)
        self.settled = True

    def settle_once(self):
        """Waits a settle for a move this run did not write yet."""
        if not self.settled:
            time.sleep(self.settle)
            self.settled = True

    def retry(self, what, attempt):
        """Calls `attempt` until it answers (value, None); an answer of
        (None, (status, why)) is asked again for a status in RETRIED, for
        --wait-seconds, and ends the run for any other."""
        deadline = time.monotonic() + self.wait
        busy = BUSY_FIRST_WAIT
        while True:
            done, why = attempt()
            if why is None:
                return done
            status, answer = why
            if status not in RETRIED or permanent(answer):
                raise plan.Refused(f"{what}: {status} {answer}")
            left = deadline - time.monotonic()
            if left <= 0:
                raise plan.Refused(f"{what}: gave up after {self.wait} s: {status} {answer}")
            if status == 429:
                # A node's budget is spent: back off, doubling, with jitter
                # so workers refused together do not ask again together.
                wait = busy * random.uniform(0.5, 1.0)
                busy = min(busy * 2, BUSY_MAX_WAIT)
            else:
                wait = POLL
            if self.stopping.wait(min(wait, left)):
                raise plan.Refused(f"{what}: stopped, another call of the step was refused")

    def each(self, items, work):
        """[work(item)] for each item, in order, on up to --workers threads;
        the first exception is raised once the calls already asked ended,
        and no item after it is started."""
        items = list(items)
        self.stopping.clear()
        if self.workers == 1 or len(items) < 2:
            return [work(item) for item in items]
        done = [None] * len(items)
        with concurrent.futures.ThreadPoolExecutor(max_workers=self.workers) as pool:
            futures = {pool.submit(work, item): at for at, item in enumerate(items)}
            try:
                for f in concurrent.futures.as_completed(futures):
                    done[futures[f]] = f.result()
            except BaseException:
                # Calls not started are dropped, and those waiting to ask
                # again stop at once; a call in flight ends with its answer.
                self.stopping.set()
                for f in futures:
                    f.cancel()
                raise
        return done

    def ask(self, cluster, method, path, ok=(200,), timeout=120, body=None):
        """`retry` over one call: its answer once its status is in `ok`."""
        def attempt():
            status, answer = cluster.call(method, path, body, timeout=timeout)
            if status in ok:
                return (answer if answer is not None else {}), None
            return None, (status, answer)
        return self.retry(f"[{cluster.id}] {method} {path}", attempt)

    def names(self, source, epoch):
        """[(name, kind)] the source holds in the span, from a listing at
        `epoch` or later: the source reads each name's kind, "index",
        "alias", "stream" or "gone"."""
        src = self.clusters[source]
        found, after = [], None
        # One LIST of the catalog a page: what a retire's walk costs.
        self.pages = 0
        while True:
            # A node behind the epoch answers 409 before it reads anything.
            path = (f"/_serverless/slot_moves/_names?target={q(self.to)}"
                    f"&lo={self.lo}&hi={self.hi}&epoch={epoch}")
            if after is not None:
                path += f"&after={q(after)}"
            def listed(path=path):
                # A page reads each name's register: a slow store is waited for.
                status, page = src.call("GET", path, timeout=LONG)
                if status != 200:
                    return None, (status, page)
                # A node not yet at the epoch is asked again.
                if page["epoch"] < epoch:
                    return None, (409, f"listed at epoch {page['epoch']}, before {epoch}")
                return page, None
            page = self.retry(f"[{source}] GET {path}", listed)
            self.pages += 1
            found += page["names"]
            after = page["next"]
            if after is None:
                break
        out = []
        for entry in found:
            if not isinstance(entry, dict):
                raise plan.Refused(f"[{source}] lists names without their kinds: "
                                   "upgrade its nodes, or run again with --abort")
            # Aliases reaching outside the span: an alias's members, or the
            # aliases naming an index, as the source read them.
            self.outside[entry["name"]] = entry.get("outside") or []
            out.append((entry["name"], entry["kind"]))
        return out

    def kinds(self, source, epoch):
        """[(name, kind)] of the names this run listed, read again at
        `epoch` or later, a page of names a call (AC-48)."""
        src = self.clusters[source]
        path = (f"/_serverless/slot_moves/_names/_kinds?target={q(self.to)}"
                f"&lo={self.lo}&hi={self.hi}&epoch={epoch}")
        out = []
        for at in range(0, len(self.known), KINDS_PAGE):
            page = self.known[at:at + KINDS_PAGE]
            answer = self.ask(src, "POST", path, body={"names": page}, timeout=LONG)
            for entry in answer["names"]:
                self.outside[entry["name"]] = entry.get("outside") or []
                out.append((entry["name"], entry["kind"]))
        return out

    def indices(self, source, epoch):
        return [name for name, kind in self.names(source, epoch) if kind == "index"]

    def run(self):
        while True:
            try:
                if self.run_once():
                    return
            except Lost as e:
                # The freeze that stands may be another run's, later; the
                # names this run listed may be of a move since called off.
                self.frozen_at = None
                self.known = None
                self.followed = None
                self.lost(e)

    def check_progress(self, rank):
        """Ends the run when another run sent the span back from where
        this run had it (`rank`, how far it stands, only ever rises)."""
        if rank < self.reached:
            raise plan.Refused(f"slots {self.lo}-{self.hi} went back while this run ran: "
                               "another run called the move off or moved it again; "
                               "run again to go on from where they stand")
        self.reached = rank

    def run_once(self):
        """One step of the move; True once it ended."""
        while True:
            current = self.read()
            where = plan.state(current, self.lo, self.hi)
            todo = plan.step(where, self.to)
            self.check_progress(plan.progress(where, self.to))
            if todo == "done":
                if self.record:
                    record.bring(self, "flipped")
                else:
                    record.finish(self, "flipped")
                say(f"slots {self.lo}-{self.hi} are [{self.to}]'s")
                return True
            source = where[1]
            if self.record is None:
                if todo == "start":
                    record.check_not_back(self)
                if record.being_called_off(self, source):
                    raise plan.Refused("the move is being called off: run --abort again")
                record.take(self, source)
            if todo == "start":
                self.write(plan.with_span(current, self.lo, self.hi, source, self.to), source)
                continue
            self.settle_once()
            if todo == "follow":
                # A chunk of a wide move was followed with the others.
                if self.followed is None:
                    self.follow(source, current.epoch)
                self.frozen_at = int(time.time() * 1000)
                self.write(plan.with_span(current, self.lo, self.hi, source, self.to, True), source)
            else:
                record.mark(self, "frozen")
                self.land(source, current.epoch)
                if self.stop_before_flip:
                    say("landed; stopped before the flip")
                    return True
                gained = max(self.frozen_at or int(time.time() * 1000), plan.latest_gained(current))
                self.write(plan.with_span(current, self.lo, self.hi, self.to, gained=gained), source)

    def follow(self, source, epoch, names=None):
        tgt = self.clusters[self.to]
        names = self.names(source, epoch) if names is None else names
        carry.check_span(self, names)
        carry.check_templates(self, names)
        indices = [name for name, kind in names if kind == "index"]

        def start(name):
            status = self.ask(tgt, "GET", f"/_serverless/slot_moves/_follow?index={q(name)}")
            if status.get("status") == "REPLICATION NOT IN PROGRESS":
                self.ask(tgt, "POST", f"/_serverless/slot_moves/_follow?index={q(name)}"
                                      f"&remote={q(self.remote)}", timeout=LONG)
            elif (status.get("leader_alias"), status.get("leader_index")) != (self.remote, name):
                raise plan.Refused(f"[{self.to}] follows {status} into [{name}], not this move's")
        self.each(indices, start)

        def wait_synced(name):
            def synced():
                status, answer = tgt.call(
                    "GET", f"/_serverless/slot_moves/_follow?index={q(name)}")
                state = (answer or {}).get("status")
                if state in ("FAILED", "PAUSED", "REPLICATION NOT IN PROGRESS"):
                    raise plan.Refused(f"the follow into [{name}] is {state}: {answer}; "
                                       "resume it, or run again with --abort")
                if state == "SYNCING":
                    return True, None
                # Still bootstrapping: asked again.
                return None, (409 if status == 200 else status, answer)
            self.retry(f"sync [{name}]", synced)
        self.each(indices, wait_synced)
        self.followed = set(indices)
        self.known = [name for name, _ in names]
        say(f"followed {len(indices)} indices")

    def land(self, source, epoch):
        src, tgt = self.clusters[source], self.clusters[self.to]
        # The names are final since the moving epoch settled (AC-47): a run
        # that listed them reads the same names again at the freeze epoch,
        # no LIST; a resumed run lists them.
        names = self.kinds(source, epoch) if self.known is not None else self.names(source, epoch)
        # Aliases are final from the freeze: checked again against it.
        carry.check_span(self, names)
        indices = [name for name, kind in names if kind == "index"]
        gone = sorted((self.followed or set()) - set(indices))
        if gone:
            # A copy of an index gone from the source would be served after
            # the flip.
            raise plan.Refused(f"{gone} were followed and are gone from [{source}]: "
                               "run again with --abort")
        # A seal names the move's record, so the source's automatic retire
        # deletes only the copies this move sealed (AC-40).
        named = f"&move={q(self.record[1])}" if self.record else ""
        self.each(indices, lambda name: self.ask(
            src, "POST", f"/_serverless/slot_moves/_seal?index={q(name)}{named}", timeout=LONG))
        if self.record:
            # Its aliases and data streams first: the retire deletes each
            # before its members (AC-44).
            self.post_names(src, carry.carried(names) + indices)
        self.each(indices, lambda name: self.ask(
            tgt, "POST", f"/_serverless/slot_moves/_land?index={q(name)}", timeout=LONG))
        say(f"sealed and landed {len(indices)} indices")
        carry.carry(self, names)

    def post_names(self, src, indices):
        """Posts the names this run sealed to the move's record, so the
        source's automatic retire reads them instead of the whole catalog
        (AC-42), when that saves more LISTs than it writes: parts and one
        register swap against the listing's pages. A refusal costs only
        that: the retire then walks."""
        parts = [indices[i:i + NAMES_PART] for i in range(0, len(indices), NAMES_PART)]
        if not parts or len(parts) + 1 >= self.pages:
            say(f"{len(parts)} parts of names cost more than {self.pages} pages of the "
                "catalog: the retire walks it")
            return
        for part, names in enumerate(parts):
            last = "&last=true" if part == len(parts) - 1 else ""
            path = (f"/_serverless/slot_moves/_record/_names?id={q(self.record[1])}"
                    f"&run={q(self.run_id)}&part={part}{last}")
            for _ in range(NAMES_TRIES):
                status, answer = src.call("POST", path, {"names": names}, timeout=LONG)
                if status not in (0, 503):
                    break
                time.sleep(POLL)
            if status != 200:
                say(f"names not posted ({status}: {answer}); the retire walks the catalog")
                return

    def abort(self):
        while True:
            try:
                if self.abort_once():
                    return
            except Lost as e:
                self.lost(e)

    def abort_once(self):
        return abort.abort_once(self)

    def retire(self, source):
        retire.retire(self, source)

def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    p.add_argument("--cluster", action="append", required=True, help="id=url")
    p.add_argument("--slots", required=True)
    p.add_argument("--to", required=True)
    p.add_argument("--remote")
    p.add_argument("--user")
    p.add_argument("--abort", action="store_true")
    p.add_argument("--stop-before-flip", action="store_true")
    p.add_argument("--wait-seconds", type=float, default=600)
    p.add_argument("--settle-seconds", type=float)
    p.add_argument("--retire", action="store_true")
    p.add_argument("--from", dest="source")
    p.add_argument("--take-from-job", action="store_true")
    p.add_argument("--chunk-slots", type=int, default=0,
                   help="move the span in chunks of this many slots, each its own move (AC-50)")
    p.add_argument("--workers", type=int, default=WORKERS,
                   help="calls of one step asked at once (1 asks them in turn)")
    args = p.parse_args(argv)
    clusters = {}
    for spec in args.cluster:
        cid, eq, url = spec.partition("=")
        if not eq or not url:
            p.error(f"--cluster [{spec}] must read id=url")
        clusters[cid] = Cluster(cid, url, args.user)
    if args.to not in clusters:
        p.error(f"--to [{args.to}] is not a --cluster")
    if args.retire and (args.abort or not args.source):
        p.error("--retire takes --from, the cluster the slots moved from, and no --abort")
    if not args.abort and not args.retire and not args.remote:
        p.error("--remote names the alias the target reads the source's store under")
    try:
        lo, hi = plan.span(args.slots)

        def make(a, b):
            return Move(clusters, a, b, args.to, args.remote, args.wait_seconds,
                        args.stop_before_flip, args.settle_seconds, args.workers)
        if args.chunk_slots > 0 and (args.retire or args.stop_before_flip):
            p.error("--chunk-slots takes no --retire or --stop-before-flip")
        if args.chunk_slots > 0:
            if args.abort:
                chunks.abort(make, lo, hi, args.to)
            else:
                chunks.run(make, lo, hi, args.to, args.chunk_slots)
            return 0
        move = Move(clusters, lo, hi, args.to, args.remote, args.wait_seconds,
                    args.stop_before_flip, args.settle_seconds, args.workers)
        if args.retire:
            move.take_from_job = args.take_from_job
            move.retire(args.source)
        else:
            move.abort() if args.abort else move.run()
    except plan.Refused as e:
        print(f"refused: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
