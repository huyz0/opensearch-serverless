import sys, os
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from lib import *
A = "/_plugins/_alerting"
SRC = "compat-dt-src"
EMPTY = "compat-dt-empty"
sched = {"period": {"interval": 1, "unit": "MINUTES"}}
QUERIES = [
    {"id": "q1", "name": "first", "query": "city:x", "tags": ["t"]},
    {"id": "q2", "name": "second", "query": "kind:a", "tags": []},
    {"id": "q3", "name": "third", "query": "city:y", "tags": ["t", "u"]},
]
CONDITIONS = ['query[tag=t]', 'query[tag=u]', 'query[tag=]', 'query[name=second]', 'query[id=q1] && query[tag=t]',
              'query[id=q1] || query[id=q2]', '!query[tag=t]', 'query[tag=t] && !query[name=second]', 'query[tag=t] && query[tag=u]',
              'query[name=first] && query[name=second]']
SYNTAX = ['(query[tag=t] || query[tag=u]) && query[name=second]', 'query[tag=u] || query[tag=t] && query[name=second]', 'query[tag=t]&&query[name=second]',
          '!(query[tag=u] || query[name=second])', '!!query[tag=u]', 'query[ tag = u ]', 'query[tag=t] && (query[name=second]', 'QUERY[tag=u]', 'query[tag=t] & query[name=second]', 'query[tag=u] query[name=second]']
MORE = ['query[tag=""]', 'query[tag="t"]', 'query[tag=nope]', 'true', 'query[tag=t] || query[tag=u]']
def dmon(name, indices, conds=(), queries=QUERIES):
    return {"type": "monitor", "name": name, "monitor_type": "doc_level_monitor", "enabled": False, "schedule": sched,
        "inputs": [{"doc_level_input": {"description": "d", "indices": indices, "queries": queries}}],
        "triggers": [{"document_level_trigger": {"id": "trig-%d" % i, "name": "t%d" % i, "severity": "1", "condition": {"script": {"source": c, "lang": "painless"}}, "actions": []}} for i, c in enumerate(conds)]}
steps = [
 step("create monitor with many triggers", "POST", A + "/monitors", dmon("dt-many", [SRC], CONDITIONS), capture={"many": "/_id"}),
 step("dry run over the documents", "POST", A + "/monitors/{many}/_execute", {}, {"dryrun": "true"}),
 step("create monitor with more triggers", "POST", A + "/monitors", dmon("dt-more", [SRC], MORE), capture={"more": "/_id"}),
 step("dry run of the more triggers", "POST", A + "/monitors/{more}/_execute", {}, {"dryrun": "true"}),
 step("create monitor with syntax triggers", "POST", A + "/monitors", dmon("dt-syntax", [SRC], SYNTAX), capture={"syn": "/_id"}),
 step("dry run of the syntax triggers", "POST", A + "/monitors/{syn}/_execute", {}, {"dryrun": "true"}),
 step("create monitor over an empty index", "POST", A + "/monitors", dmon("dt-empty", [EMPTY], ['query[tag="t"]']), capture={"emp": "/_id"}),
 step("run over the empty index", "POST", A + "/monitors/{emp}/_execute", {}),
 step("index into the empty index", "POST", "/" + EMPTY + "/_bulk", None, {"refresh": "true"}, raw='{"index":{"_id":"n1"}}\n{"city":"x","kind":"a"}\n{"index":{"_id":"n2"}}\n{"city":"y","kind":"b"}\n', ctype="application/x-ndjson"),
 step("run again after the first documents", "POST", A + "/monitors/{emp}/_execute", {}),
 step("run once more with nothing new", "POST", A + "/monitors/{emp}/_execute", {}),
 step("create monitor over a filled index", "POST", A + "/monitors", dmon("dt-filled", [SRC], ['query[tag="t"]']), capture={"fil": "/_id"}),
 step("run over the filled index", "POST", A + "/monitors/{fil}/_execute", {}),
 step("index into the filled index", "POST", "/" + SRC + "/_bulk", None, {"refresh": "true"}, raw='{"index":{"_id":"n3"}}\n{"city":"x","kind":"a"}\n', ctype="application/x-ndjson"),
 step("run again over the filled index", "POST", A + "/monitors/{fil}/_execute", {}),
]
VOL = ["took", "_seq_no", "_primary_term", "enabled_time", "last_update_time", "execution_time", "start_time", "end_time", "period_start", "period_end", "last_run_context", "run_id", "trigger_run_result_id", "execution_id", "id"]
run(sys.argv[1:], "alerting doc triggers", "Stock Alerting: which documents a document-level trigger condition selects, the answer shape, and how a first run treats an empty or filled index.",
    steps, volatile=VOL,
    cleanup=[("DELETE", "/" + SRC + "," + EMPTY, None, {"ignore_unavailable": "true"})] + [("POST", "/" + i + "/_delete_by_query", {"query": {"match_all": {}}}, {"refresh": "true", "ignore_unavailable": "true"}) for i in (".opendistro-alerting-config", ".opendistro-alerting-alerts", ".opendistro-alerting-alert-history-write")],
    setup=[("PUT", "/" + EMPTY, {"settings": {"number_of_shards": 1, "number_of_replicas": 0}, "mappings": {"properties": {"city": {"type": "keyword"}, "kind": {"type": "keyword"}}}}),
           ("PUT", "/" + SRC, {"settings": {"number_of_shards": 1, "number_of_replicas": 0}, "mappings": {"properties": {"city": {"type": "keyword"}, "kind": {"type": "keyword"}}}}),
           ("POST", "/" + SRC + "/_bulk", None, {"refresh": "true"}, '{"index":{"_id":"d1"}}\n{"city":"x","kind":"a"}\n{"index":{"_id":"d2"}}\n{"city":"x","kind":"b"}\n{"index":{"_id":"d3"}}\n{"city":"y","kind":"a"}\n{"index":{"_id":"d4"}}\n{"city":"z","kind":"b"}\n')],
    setup_note=f"index {SRC}: d1 (x,a: q1,q2) d2 (x,b: q1) d3 (y,a: q3,q2) d4 (z,b: none); index {EMPTY}: empty")
