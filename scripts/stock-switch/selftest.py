#!/usr/bin/env python3
"""Offline checks of switch.py's plan: refusals, the target's body, the
alias flip and the sample comparison (docs/specs/stock-switch)."""
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import plan as switch  # noqa: E402,N813


def check(what, got, want):
    if got != want:
        sys.exit(f"selftest: {what}: got {got!r}, want {want!r}")


def source(settings=None, mappings=None):
    base = {"index.number_of_shards": "2", "index.uuid": "u1", "index.number_of_replicas": "1"}
    base.update(settings or {})
    return {"settings": base, "mappings": mappings or {"dynamic": "strict", "properties": {"k": {"type": "keyword"}}}}


OPEN = {"state": "open", "routing_num_shards": 8}


def why(src, name="logs", state=OPEN, plugins=(), members=("rust-1",), dynamic=None):
    return switch.refusals(name, src, state, set(plugins), list(members), dynamic)


def refusals():
    check("plain", why(source()), [])
    check("closed", why(source(), state={"state": "close"}), ["the index is closed"])
    check("data stream", len(why(source(), name=".ds-logs-000001")), 2)
    check("hidden", why(source({"index.hidden": "true"})), ["a hidden or system index"])
    check("moved", why(source({switch.MARKER: "true"})), ["already a serverless index"])
    off = why(source(mappings={"dynamic": "strict", "_source": {"enabled": False}}))
    check("source off", off, ["_source is disabled, so there is nothing to copy from"])
    some = why(source(mappings={"dynamic": "strict", "_source": {"excludes": ["x"]}}))
    check("source filtered", some, ["_source keeps only some fields, so a copy would lose the others"])
    dyn = why(source(mappings={"properties": {"o": {"properties": {"a": {"type": "long"}}}}}))
    check("dynamic root", dyn[0].startswith("dynamic mapping at <root>"), True)
    inner = {"dynamic": "false", "properties": {"o": {"dynamic": True, "properties": {}}}}
    check("dynamic inner", why(source(mappings=inner))[0].startswith("dynamic mapping at o "), True)
    check("dynamic chosen", why(source(mappings=inner), dynamic="strict"), [])
    check("partition", why(source({"index.routing_partition_size": "2"})), ["index.routing_partition_size above 1"])
    check("sort", why(source({"index.sort.field": "k", "index.sort.order": "asc"})),
          [switch.REFUSED["index.sort."]])
    check("ism", why(source({"index.plugins.index_state_management.policy_id": "p"})),
          [switch.REFUSED["index.plugins.index_state_management."]])
    check("file", why(source({"index.analysis.filter.syn.synonyms_path": "s.txt"})),
          ["index.analysis.filter.syn.synonyms_path: an analysis file on the Java nodes' disk"])
    for key, prefix in (("index.similarity.s.type", "index.similarity."),
                        ("index.plugins.replication.follower", "index.plugins.replication."),
                        ("index.remote_store.enabled", "index.remote_store."),
                        ("index.opendistro.index_state_management.policy_id",
                         "index.opendistro.index_state_management.")):
        check(key, why(source({key: "x"})), [switch.REFUSED[prefix]])
    check("system", why(source(), name=".kibana_1"), ["a hidden or system index"])
    check("read block", why(source({"index.blocks.read": "true"}))[0].startswith("index.blocks.read "), True)
    check("write block kept", why(source({"index.blocks.write": "true"})), [])
    check("security", len(why(source(), plugins=["opensearch-security"])), 1)
    check("no member", len(why(source(), members=())), 1)


def plan_refusals():
    aliased = source()
    aliased["aliases"] = {"a": {}}
    check("plain", switch.plan_refusals(aliased, None, False, None, False), [])
    check("no alias", len(switch.plan_refusals(source(), None, False, None, False)), 1)
    check("no alias, stopped", switch.plan_refusals(source(), None, False, None, True), [])
    check("replace needs a snapshot", len(switch.plan_refusals(source(), None, True, None, False)), 1)
    check("replace", switch.plan_refusals(source(), None, True, "repo", False), [])
    off = source(mappings={"properties": {"o": {"dynamic": "false", "properties": {}}}})
    off["aliases"] = {"a": {}}
    check("strict over false", len(switch.plan_refusals(off, "strict", False, None, False)), 1)
    check("false over false", switch.plan_refusals(off, "false", False, None, False), [])


def templates():
    composable = {"index_templates": [{"name": "logs", "index_template": {"index_patterns": ["logs-*"]}},
                                      {"name": "other", "index_template": {"index_patterns": ["x*"]}}]}
    legacy = {"old": {"index_patterns": ["*-hybrid"]}}
    check("matching", switch.templates_matching("logs-hybrid", composable, legacy), ["logs", "old"])
    check("none", switch.templates_matching("orders", composable, legacy), [])
    check("absent", switch.templates_matching("orders", {}, {}), [])


def body():
    src = source({"index.analysis.analyzer.a.type": "standard", "index.refresh_interval": "5s",
                  "index.codec": "best_compression", "index.creation_date": "1",
                  "index.default_pipeline": "p"},
                 {"dynamic": "true", "_meta": {"team": "x"},
                  "properties": {"o": {"dynamic": "true", "properties": {"a": {"type": "long"}}}}})
    made, dropped = switch.target_body(src, OPEN, "logs", "u1", "strict", True)
    s = made["settings"]
    check("shards", (s["index.number_of_shards"], s["index.number_of_routing_shards"]), (2, 8))
    check("marked", (s[switch.MARKER], s["index.auto_expand_replicas"]), ("true", "0-all"))
    check("copied", (s["index.analysis.analyzer.a.type"], s["index.refresh_interval"]), ("standard", "5s"))
    check("not replicas", "index.number_of_replicas" in s, False)
    check("dropped", dropped, ["index.codec"])
    check("pipeline after the copy", "index.default_pipeline" in s, False)
    m = made["mappings"]
    check("dynamic", (m["dynamic"], "dynamic" in m["properties"]["o"]), ("strict", False))
    check("meta kept", m["_meta"]["team"], "x")
    check("record", m["_meta"][switch.META], {"from": "logs", "from_uuid": "u1", "source_was_blocked": True})
    check("source untouched", src["mappings"]["dynamic"], "true")
    unsplit, _ = switch.target_body(source(), {"state": "open"}, "logs", "u1", None, False)
    check("routing default", unsplit["settings"]["index.number_of_routing_shards"], 2)


def restore():
    check("via snapshot needs a repository",
          len(switch.plan_refusals(source(), None, True, None, False, "snapshot")), 2)
    check("via snapshot", switch.plan_refusals(source(), None, True, "repo", False, "snapshot"), [])
    src = source({"index.blocks.write": "true", "index.routing.allocation.include._name": "n1",
                  switch.MARKER: "true", "index.refresh_interval": "5s"})
    body = switch.restore_body(src, "logs", "logs-hybrid")
    check("renamed", (body["indices"], body["rename_pattern"], body["rename_replacement"]),
          ("logs", "(.+)", "logs-hybrid"))
    check("ignored", body["ignore_index_settings"],
          ["index.blocks.write", "index.routing.allocation.include._name"])
    check("marked", body["index_settings"][switch.MARKER], "true")
    check("the switch's own block, read before it was set",
          switch.restore_body(source(), "logs", "t")["ignore_index_settings"], ["index.blocks.write"])
    check("no aliases or global state", (body["include_aliases"], body["include_global_state"]), (False, False))
    check("dollar escaped", switch.restore_body(src, "a", "b$1")["rename_replacement"], "b\\$1")
    check("one snapshot a source", switch.snapshot_name("Logs", "AbC"), "switch-logs-abc")
    check("one warm snapshot a source", switch.warm_snapshot_name("Logs", "AbC"), "switch-logs-abc-warm")
    check("catch-ups take two names in turn",
          [switch.catch_up_snapshot_name("Logs", "AbC", n) for n in range(3)],
          ["switch-logs-abc-catchup-0", "switch-logs-abc-catchup-1", "switch-logs-abc-catchup-0"])
    check("a catch-up within the bound is the last", switch.catch_up_done(4.0, 20.0, 1, 5, 4) is not None, True)
    check("a faster catch-up past the bound takes another", switch.catch_up_done(9.0, 20.0, 2, 5, 4), None)
    check("the first catch-up past the bound takes another", switch.catch_up_done(30.0, None, 1, 5, 4), None)
    check("a catch-up no faster than the one before stops",
          "no less" in (switch.catch_up_done(21.0, 20.0, 2, 5, 4) or ""), True)
    check("the catch-ups stop at the most allowed", "most" in (switch.catch_up_done(9.0, 20.0, 4, 5, 4) or ""), True)
    check("warm needs a snapshot run",
          len(switch.plan_refusals(source(), None, True, "repo", False, "reindex", True)), 1)
    check("warm", switch.plan_refusals(source(), None, True, "repo", False, "snapshot", True), [])
    check("delta named when it needs a snapshot run",
          "--delta" in switch.plan_refusals(source(), None, True, "repo", False, "reindex", True)[0], True)
    mapping = {"_meta": {"team": "x"}, "properties": {"o": {"dynamic": "true", "properties": {
        "p": {"dynamic": "runtime", "properties": {}}}}, "k": {"type": "keyword"}}}
    marked = switch.marked_mapping({"mappings": mapping}, "logs", "u1", "false", True)
    check("meta kept and recorded", marked["_meta"],
          {"team": "x", switch.META: {"from": "logs", "from_uuid": "u1", "source_was_blocked": True}})
    check("dynamic set", (marked["dynamic"], marked["properties"]["o"]["dynamic"],
                          marked["properties"]["o"]["properties"]["p"]["dynamic"]), ("false", "false", "false"))
    check("source mapping untouched", mapping["properties"]["o"]["dynamic"], "true")
    plain = switch.marked_mapping({"mappings": {"properties": {"k": {"type": "keyword"}}}}, "l", "u", None, False)
    check("no dynamic asked", sorted(plain), ["_meta"])


def flip():
    aliases = {"w": {"is_write_index": True}, "f": {"filter": {"term": {"k": "a"}}, "index_routing": "1",
                                                     "search_routing": "1,2"}}
    got = switch.alias_actions("logs", "logs-hybrid", aliases, False)["actions"]
    check("flip", got, [
        {"remove": {"index": "logs", "alias": "f"}},
        {"add": {"index": "logs-hybrid", "alias": "f", "filter": {"term": {"k": "a"}},
                 "index_routing": "1", "search_routing": "1,2"}},
        {"remove": {"index": "logs", "alias": "w"}},
        {"add": {"index": "logs-hybrid", "alias": "w", "is_write_index": True}},
    ])
    named = switch.alias_actions("logs", "logs-hybrid", {}, True)["actions"]
    check("replace", named, [{"remove_index": {"index": "logs"}}, {"add": {"index": "logs-hybrid", "alias": "logs"}}])


def compare():
    hits = [{"_id": "1", "_source": {"a": 1, "b": [1, 2]}}, {"_id": "2", "_source": {"a": 2}},
            {"_id": "3", "_source": {"a": 3}}]
    docs = [{"_id": "1", "found": True, "_source": {"b": [1, 2], "a": 1}},
            {"_id": "2", "found": True, "_source": {"a": 3}}, {"_id": "3", "found": False}]
    check("differences", switch.differences(hits, docs), ["2", "3"])


class Repo:
    """A snapshot repository answering what `Switch` asks of it, its calls
    in order; `slow` names snapshots that time as 30 s, the rest as 1 s."""

    def __init__(self, states=None, slow=(), fail=False):
        self.states, self.slow, self.calls, self.fail = dict(states or {}), set(slow), [], fail

    def get(self, path, ok=(200,)):
        name = path.rsplit("/", 1)[1]
        found = self.states.get(name)
        return {"snapshots": [{"snapshot": name, "state": found}] if found else []}

    def call(self, method, path, body=None, ok=(200, 201), timeout=60):
        name = path.split("?")[0].rsplit("/", 1)[1]
        self.calls.append(f"{method} {name}")
        if method == "DELETE":
            self.states.pop(name, None)
            return 200, {}
        if self.fail:
            raise switch.Refused("snapshot failed")
        self.states[name] = "SUCCESS"
        clock.now += 30 if name in self.slow else 1
        return 200, {"snapshot": {"state": "SUCCESS", "indices": ["logs"]}}


class Clock:
    now = 0.0

    def monotonic(self):
        return self.now


clock = Clock()


def catch_ups():
    import types
    import switch as run  # noqa: N813
    run.time = clock
    run.step = lambda what: None
    c0, c1 = (switch.catch_up_snapshot_name("logs", "u1", n) for n in range(2))
    src = {"settings": {"index.uuid": "u1"}}

    def go(repo, **flags):
        args = types.SimpleNamespace(source="logs", target=None, snapshot_repo="rig", warm=False, delta=True,
                                     catch_up_seconds=5.0, catch_up_rounds=4, **flags)
        run.Switch(repo, args).catch_up(src)
        return repo
    repo = go(Repo({c0: "SUCCESS", c1: "SUCCESS"}, slow={c0}))
    check("an earlier run's catch-ups dropped, never reused; the older dropped once the newer is taken",
          repo.calls, [f"DELETE {c0}", f"DELETE {c1}", f"PUT {c0}", f"PUT {c1}", f"DELETE {c0}"])
    check("the newest catch-up kept for the block", sorted(repo.states), [c1])
    repo = Repo(slow={c0, c1})
    clock.now = 0.0
    times = iter([40, 30, 20, 10, 9])

    def timed(method, path, body=None, ok=(200, 201), timeout=60, call=repo.call):
        before = clock.now
        answer = call(method, path, body, ok, timeout)
        if method == "PUT":
            clock.now = before + next(times)
        return answer
    repo.call = timed
    go(repo)
    check("four rounds, each dropping the one two before",
          repo.calls, [f"PUT {c0}", f"PUT {c1}", f"DELETE {c0}", f"PUT {c0}", f"DELETE {c1}", f"PUT {c1}",
                       f"DELETE {c0}"])
    failed = go(Repo(fail=True))
    check("a failed catch-up warns and goes on to the block", failed.calls, [f"PUT {c0}"])
    busy = go(Repo({c0: "IN_PROGRESS"}))
    check("another run's catch-up being taken is left alone", (busy.calls, busy.states[c0]), ([], "IN_PROGRESS"))


def main():
    catch_ups()
    refusals()
    plan_refusals()
    restore()
    templates()
    body()
    flip()
    compare()
    print("selftest: ok")


if __name__ == "__main__":
    main()
