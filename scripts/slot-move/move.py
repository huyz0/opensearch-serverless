#!/usr/bin/env python3
"""Moves a range of slots from one serverless cluster to another, or calls
a move off (docs/specs/serverless-clusters AC-35). plan.py holds the
decisions, this file the calls.

  move.py --cluster a=http://a:9200 --cluster b=http://b:9200 [--cluster ...]
          --slots LO-HI --to B --remote ALIAS [--user USER:PASS]
          [--stop-before-flip] [--abort] [--wait-seconds 600]

Every cluster that follows the map is named with `--cluster id=url`, its
id as its `serverless.clusters.self`. `--remote` is the alias under which
the target reads the source's store (`cluster.remote.<alias>.store.*`).
The move reads every cluster's map first and goes on from the newest:
a cluster left behind by an earlier run is brought to it before any new
epoch is written. Each new epoch is written to the target, the source,
then the rest. So a run stopped anywhere is resumed by running it again.

Steps, each printed as it ends:

1. start: the span moves to the target (`owner>target`); no cluster
   creates a name in it from then on;
2. follow: pages through the names the source holds in the span; each must
   be an index (an alias or a data stream is refused: call the move off);
   the target follows each and the move waits until every follow syncs;
3. freeze (`owner>target!`): writes in the span are answered 503 retry;
   the names are listed again, each index sealed on the source, then
   landed on the target (a land asked again checks it, so a land whose
   answer was lost is checked before the flip);
4. flip (`target@<gained>`): the target owns the span. The source's
   copies stay until retired. `--stop-before-flip` ends the run after the
   land, writes still answered 503 in the span, for the run to be
   resumed or called off.

`--abort` calls the move off from wherever it stands, before the flip:
each copy the target's follows made is dropped, each sealed index on the
source is unsealed, and the span thaws and goes back to its owner.
"""

import argparse
import base64
import json
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

import plan

SLOTS_KEY = "serverless.clusters.slots"
SELF_KEY = "serverless.clusters.self"
POLL = 2.0


class Cluster:
    def __init__(self, cid, url, user):
        self.id, self.url = cid, url.rstrip("/")
        self.headers = {"Content-Type": "application/json"}
        if user:
            self.headers["Authorization"] = "Basic " + base64.b64encode(user.encode()).decode()
        self.opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def call(self, method, path, body=None, timeout=120):
        """(status, parsed answer or None)."""
        data = None if body is None else json.dumps(body).encode()
        req = urllib.request.Request(self.url + path, data=data, method=method,
                                     headers=self.headers)
        try:
            with self.opener.open(req, timeout=timeout) as resp:
                status, raw = resp.status, resp.read()
        except urllib.error.HTTPError as e:
            status, raw = e.code, e.read()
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
        answer = self.must("GET", "/_cluster/settings?flat_settings=true")
        return answer.get("persistent", {})

    def write_map(self, text):
        self.must("PUT", "/_cluster/settings", {"persistent": {SLOTS_KEY: text}})


def q(value):
    return urllib.parse.quote(value, safe="")


def say(text):
    print(text, flush=True)


class Move:
    def __init__(self, clusters, lo, hi, to, remote, wait, stop_before_flip=False):
        self.clusters = clusters
        self.stop_before_flip = stop_before_flip
        self.lo, self.hi, self.to, self.remote, self.wait = lo, hi, to, remote, wait
        self.frozen_at = None

    def read(self):
        """The newest map, every cluster brought to it."""
        texts = {}
        for c in self.clusters.values():
            held = c.settings()
            if held.get(SELF_KEY) != c.id:
                raise plan.Refused(f"[{c.url}] is cluster [{held.get(SELF_KEY)}], not [{c.id}]")
            texts[c.id] = held.get(SLOTS_KEY)
        current, behind = plan.current(texts)
        for cid in behind:
            self.clusters[cid].write_map(current.text())
            say(f"caught up [{cid}] to epoch {current.epoch}")
        return current

    def write(self, next_map, source):
        for cid in plan.write_order(self.clusters, source, self.to):
            self.clusters[cid].write_map(next_map.text())
        say(f"epoch {next_map.epoch}: {next_map.text()}")

    def retry(self, what, attempt):
        """Calls `attempt` until it answers True, for --wait-seconds."""
        deadline = time.monotonic() + self.wait
        while True:
            done, why = attempt()
            if done:
                return
            if time.monotonic() > deadline:
                raise plan.Refused(f"{what}: gave up after {self.wait} s: {why}")
            time.sleep(POLL)

    def names(self, source):
        """The indices the source holds in the moving span."""
        src = self.clusters[source]
        found, after = [], None
        while True:
            path = f"/_serverless/slot_moves/_names?target={q(self.to)}"
            if after is not None:
                path += f"&after={q(after)}"
            page = src.must("GET", path)
            found += page["names"]
            after = page["next"]
            if after is None:
                break
        indices = []
        for name in found:
            status, answer = src.call("GET", f"/{q(name)}/_settings?flat_settings=true")
            if status not in (200, 404):
                raise plan.Refused(f"[{source}] _settings of [{name}] answered {status}: {answer}")
            kind = plan.kind_of(name, answer if status == 200 else None)
            if kind == "other":
                raise plan.Refused(
                    f"[{name}] is an alias or a data stream, which a move does not carry yet: "
                    "run again with --abort")
            if kind == "index":
                indices.append(name)
        return indices

    def run(self):
        while True:
            current = self.read()
            where = plan.state(current, self.lo, self.hi)
            todo = plan.step(where, self.to)
            if todo == "done":
                say(f"slots {self.lo}-{self.hi} are [{self.to}]'s")
                return
            source = where[1]
            if todo == "start":
                self.write(plan.with_span(current, self.lo, self.hi, source, self.to), source)
            elif todo == "follow":
                self.follow(source)
                self.frozen_at = int(time.time() * 1000)
                self.write(plan.with_span(current, self.lo, self.hi, source, self.to, True), source)
            else:
                self.land(source)
                if self.stop_before_flip:
                    say("landed; stopped before the flip")
                    return
                gained = max(self.frozen_at or int(time.time() * 1000), plan.latest_gained(current))
                self.write(plan.with_span(current, self.lo, self.hi, self.to, gained=gained), source)

    def follow(self, source):
        tgt = self.clusters[self.to]
        indices = self.names(source)
        for name in indices:
            def started(name=name):
                status, answer = tgt.call(
                    "GET", f"/_serverless/slot_moves/_follow?index={q(name)}")
                if status == 200 and answer.get("status") != "REPLICATION NOT IN PROGRESS":
                    return True, None
                status, answer = tgt.call(
                    "POST", f"/_serverless/slot_moves/_follow?index={q(name)}&remote={q(self.remote)}")
                return status == 200, f"{status} {answer}"
            self.retry(f"follow [{name}]", started)
        for name in indices:
            def synced(name=name):
                status, answer = tgt.call(
                    "GET", f"/_serverless/slot_moves/_follow?index={q(name)}")
                state = (answer or {}).get("status")
                if state in ("FAILED", "PAUSED"):
                    raise plan.Refused(f"the follow into [{name}] is {state}: {answer}; "
                                       "resume it, or run again with --abort")
                return state == "SYNCING", f"{status} {answer}"
            self.retry(f"sync [{name}]", synced)
        say(f"followed {len(indices)} indices")

    def land(self, source):
        src, tgt = self.clusters[source], self.clusters[self.to]
        indices = self.names(source)
        for name in indices:
            def sealed(name=name):
                status, answer = src.call("POST", f"/_serverless/slot_moves/_seal?index={q(name)}")
                return status == 200, f"{status} {answer}"
            self.retry(f"seal [{name}]", sealed)
        for name in indices:
            def landed(name=name):
                status, answer = tgt.call("POST", f"/_serverless/slot_moves/_land?index={q(name)}")
                return status == 200, f"{status} {answer}"
            self.retry(f"land [{name}]", landed)
        say(f"sealed and landed {len(indices)} indices")

    def abort(self):
        while True:
            current = self.read()
            where = plan.state(current, self.lo, self.hi)
            if plan.abort_step(where) == "done":
                say(f"slots {self.lo}-{self.hi} are [{where[1]}]'s; no move to call off")
                return
            source, target = where[1], where[2]
            if target != self.to:
                raise plan.Refused(f"the slots move to [{target}], not [{self.to}]")
            self.drop(source)
            if where[0] == "frozen":
                self.unseal(source)
                self.write(plan.with_span(current, self.lo, self.hi, source, self.to), source)
            else:
                self.write(plan.with_span(current, self.lo, self.hi, source), source)

    def drop(self, source):
        tgt = self.clusters[self.to]
        for name in self.names(source):
            def dropped(name=name):
                status, answer = tgt.call("POST", f"/_serverless/slot_moves/_drop?index={q(name)}")
                # 409 with no follow of this move into the name: nothing to drop.
                if status == 409 and "not made by a move" in json.dumps(answer):
                    return True, None
                return status == 200, f"{status} {answer}"
            self.retry(f"drop [{name}]", dropped)
        say("dropped the target's copies")

    def unseal(self, source):
        src = self.clusters[source]
        for name in self.names(source):
            def lifted(name=name):
                status, answer = src.call(
                    "POST", f"/_serverless/slot_moves/_seal?index={q(name)}&lift=true")
                return status == 200, f"{status} {answer}"
            self.retry(f"unseal [{name}]", lifted)
        say("unsealed the source's indices")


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
    args = p.parse_args(argv)
    clusters = {}
    for spec in args.cluster:
        cid, eq, url = spec.partition("=")
        if not eq or not url:
            p.error(f"--cluster [{spec}] must read id=url")
        clusters[cid] = Cluster(cid, url, args.user)
    if args.to not in clusters:
        p.error(f"--to [{args.to}] is not a --cluster")
    if not args.abort and not args.remote:
        p.error("--remote names the alias the target reads the source's store under")
    try:
        lo, hi = plan.span(args.slots)
        move = Move(clusters, lo, hi, args.to, args.remote, args.wait_seconds,
                    args.stop_before_flip)
        move.abort() if args.abort else move.run()
    except plan.Refused as e:
        print(f"refused: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
