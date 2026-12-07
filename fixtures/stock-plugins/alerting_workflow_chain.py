import sys, os
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from lib import *
A = "/_plugins/_alerting"
SRC = "compat-chain-src"
SRC2 = "compat-chain-two"
sched = {"period": {"interval": 1, "unit": "MINUTES"}}
def dmon(name, query, indices=None):
    return {"type": "monitor", "name": name, "monitor_type": "doc_level_monitor", "enabled": False, "schedule": sched,
        "inputs": [{"doc_level_input": {"description": "d", "indices": indices or [SRC], "queries": [{"id": "q-" + name, "name": "q-" + name, "query": query, "tags": []}]}}],
        "triggers": [{"document_level_trigger": {"id": "trig-" + name, "name": "t", "severity": "1", "condition": {"script": {"source": "query[tag=\"\"]", "lang": "painless"}}, "actions": []}}]}
def qmon(name):
    return {"type": "monitor", "name": name, "monitor_type": "query_level_monitor", "enabled": False, "schedule": sched,
        "inputs": [{"search": {"indices": [SRC], "query": {"size": 0, "query": {"match_all": {}}}}}],
        "triggers": [{"query_level_trigger": {"id": "trig-" + name, "name": "t", "severity": "1", "condition": {"script": {"source": "ctx.results[0].hits.total.value > 0", "lang": "painless"}}, "actions": []}}]}
def wf(name, *ids, trigger=None, chain=None):
    w = {"name": name, "enabled": False, "schedule": sched, "workflow_type": "composite",
        "inputs": [{"composite_input": {"sequence": {"delegates": [{"order": i + 1, "monitor_id": m} for i, m in enumerate(ids)]}}}],
        "triggers": [{"chained_alert_trigger": {"id": "ct-" + name, "name": "ct", "severity": "1", "condition": {"script": {"source": trigger or " && ".join("monitor[id=%s]" % i for i in ids), "lang": "painless"}}, "actions": []}}]}
    for d in w["inputs"][0]["composite_input"]["sequence"]["delegates"]:
        if chain and d["monitor_id"] in chain:
            d["chained_monitor_findings"] = {"monitor_id": chain[d["monitor_id"]]}
    return w
steps = [
 step("create doc monitor on a", "POST", A + "/monitors", dmon("da", "a:y"), capture={"da": "/_id"}),
 step("create doc monitor on b", "POST", A + "/monitors", dmon("db", "b:y"), capture={"db": "/_id"}),
 step("create doc monitor on c", "POST", A + "/monitors", dmon("dc", "c:y"), capture={"dc": "/_id"}),
 step("create doc monitor that matches nothing", "POST", A + "/monitors", dmon("dn", "a:zzz"), capture={"dn": "/_id"}),
 step("create query monitor", "POST", A + "/monitors", qmon("qm"), capture={"qm": "/_id"}),
 step("create workflow a then b", "POST", A + "/workflows", wf("wf-ab", "{da}", "{db}", chain={"{db}": "{da}"}), capture={"wab": "/_id"}),
 step("execute a then b", "POST", A + "/workflows/{wab}/_execute", {}),
 step("index batch 1", "POST", "/" + SRC + "/_bulk", None, {"refresh": "true"}, raw='{"index":{"_id":"e1"}}\n{"a":"y","b":"y","c":"y"}\n{"index":{"_id":"e2"}}\n{"a":"y","b":"n","c":"y"}\n{"index":{"_id":"e3"}}\n{"a":"n","b":"y","c":"y"}\n', ctype="application/x-ndjson"),
 step("execute a then b with new documents", "POST", A + "/workflows/{wab}/_execute", {}),
 step("create workflow b then a", "POST", A + "/workflows", wf("wf-ba", "{db}", "{da}", chain={"{da}": "{db}"}), capture={"wba": "/_id"}),
 step("execute b then a to start its context", "POST", A + "/workflows/{wba}/_execute", {}),
 step("index batch 2", "POST", "/" + SRC + "/_bulk", None, {"refresh": "true"}, raw='{"index":{"_id":"f1"}}\n{"a":"y","b":"y","c":"n"}\n{"index":{"_id":"f2"}}\n{"a":"y","b":"n","c":"n"}\n{"index":{"_id":"f3"}}\n{"a":"n","b":"y","c":"n"}\n', ctype="application/x-ndjson"),
 step("execute b then a with new documents", "POST", A + "/workflows/{wba}/_execute", {}),
 step("create workflow a then c", "POST", A + "/workflows", wf("wf-ac", "{da}", "{dc}", chain={"{dc}": "{da}"}), capture={"wac": "/_id"}),
 step("execute a then c to start its context", "POST", A + "/workflows/{wac}/_execute", {}),
 step("index batch 3", "POST", "/" + SRC + "/_bulk", None, {"refresh": "true"}, raw='{"index":{"_id":"g1"}}\n{"a":"y","b":"y","c":"y"}\n{"index":{"_id":"g2"}}\n{"a":"y","b":"n","c":"n"}\n{"index":{"_id":"g3"}}\n{"a":"n","b":"y","c":"y"}\n', ctype="application/x-ndjson"),
 step("execute a then c with new documents", "POST", A + "/workflows/{wac}/_execute", {}),
 step("create workflow chained to a later delegate", "POST", A + "/workflows", wf("wf-later", "{da}", "{db}", chain={"{da}": "{db}"})),
 step("create workflow chained to itself", "POST", A + "/workflows", wf("wf-self", "{da}", "{db}", chain={"{db}": "{db}"})),
 step("create workflow chained to a non delegate", "POST", A + "/workflows", wf("wf-nd", "{da}", "{db}", chain={"{db}": "{dc}"})),
 step("create workflow chained to a missing monitor", "POST", A + "/workflows", wf("wf-miss", "{da}", "{db}", chain={"{db}": "nope"})),
 step("create workflow chained to a query monitor", "POST", A + "/workflows", wf("wf-cq", "{qm}", "{db}", chain={"{db}": "{qm}"})),
 step("create workflow a then query chained", "POST", A + "/workflows", wf("wf-aqc", "{da}", "{qm}", chain={"{qm}": "{da}"}), capture={"waqc": "/_id"}),
 step("create workflow none then b chained", "POST", A + "/workflows", wf("wf-nb", "{dn}", "{db}", chain={"{db}": "{dn}"}), capture={"wnb": "/_id"}),
 step("get workflow with a chained delegate", "GET", A + "/workflows/{waqc}"),
 step("execute a then query chained", "POST", A + "/workflows/{waqc}/_execute", {}),
 step("execute none then b to start its context", "POST", A + "/workflows/{wnb}/_execute", {}),
 step("index batch 4", "POST", "/" + SRC + "/_bulk", None, {"refresh": "true"}, raw='{"index":{"_id":"h1"}}\n{"a":"y","b":"y","c":"y"}\n{"index":{"_id":"h2"}}\n{"a":"y","b":"n","c":"n"}\n{"index":{"_id":"h3"}}\n{"a":"n","b":"y","c":"y"}\n', ctype="application/x-ndjson"),
 step("execute none then b with new documents", "POST", A + "/workflows/{wnb}/_execute", {}),
 step("execute a then query chained with new documents", "POST", A + "/workflows/{waqc}/_execute", {}),
 step("create doc monitor on a over two indices", "POST", A + "/monitors", dmon("dx", "a:y", [SRC, SRC2]), capture={"dx": "/_id"}),
 step("create doc monitor on b over two indices", "POST", A + "/monitors", dmon("dy", "b:y", [SRC, SRC2]), capture={"dy": "/_id"}),
 step("create workflow over two indices", "POST", A + "/workflows", wf("wf-two", "{dx}", "{dy}", chain={"{dy}": "{dx}"}), capture={"wtwo": "/_id"}),
 step("execute over two indices to start its context", "POST", A + "/workflows/{wtwo}/_execute", {}),
 step("index batch 5", "POST", "/" + SRC + "/_bulk", None, {"refresh": "true"}, raw='{"index":{"_id":"k1"}}\n{"a":"y","b":"y","c":"n"}\n{"index":{"_id":"k2"}}\n{"a":"n","b":"y","c":"n"}\n', ctype="application/x-ndjson"),
 step("index batch 5 in the second index", "POST", "/" + SRC2 + "/_bulk", None, {"refresh": "true"}, raw='{"index":{"_id":"m1"}}\n{"a":"n","b":"y","c":"n"}\n{"index":{"_id":"m2"}}\n{"a":"n","b":"y","c":"n"}\n', ctype="application/x-ndjson"),
 step("execute over two indices with new documents", "POST", A + "/workflows/{wtwo}/_execute", {}),
]
VOL = ["took", "_seq_no", "_primary_term", "enabled_time", "last_update_time", "execution_time", "start_time", "end_time", "period_start", "period_end", "last_run_context", "run_id", "trigger_run_result_id", "execution_id", "execution_start_time", "execution_end_time", "acknowledged_time", "last_notification_time", "max_score", "_score", "id", "timestamp", "related_doc_ids"]
run(sys.argv[1:], "alerting workflow chain", "Stock Alerting: what a workflow hands from one delegate to the next (doc-level findings narrow a later doc-level delegate).",
    steps, volatile=VOL,
    cleanup=[("DELETE", "/" + SRC + "," + SRC2, None, {"ignore_unavailable": "true"})] + [("POST", "/" + i + "/_delete_by_query", {"query": {"match_all": {}}}, {"refresh": "true", "ignore_unavailable": "true"}) for i in (".opendistro-alerting-config", ".opendistro-alerting-alerts", ".opendistro-alerting-alert-history-write")],
    setup=[("PUT", "/" + SRC2, {"settings": {"number_of_shards": 1, "number_of_replicas": 0}, "mappings": {"properties": {"a": {"type": "keyword"}, "b": {"type": "keyword"}, "c": {"type": "keyword"}}}}),
           ("PUT", "/" + SRC, {"settings": {"number_of_shards": 1, "number_of_replicas": 0}, "mappings": {"properties": {"a": {"type": "keyword"}, "b": {"type": "keyword"}, "c": {"type": "keyword"}}}}),
           ("POST", "/" + SRC + "/_bulk", None, {"refresh": "true"}, '{"index":{"_id":"d1"}}\n{"a":"y","b":"y","c":"n"}\n{"index":{"_id":"d2"}}\n{"a":"y","b":"n","c":"n"}\n{"index":{"_id":"d3"}}\n{"a":"n","b":"y","c":"n"}\n')],
    setup_note=f"index {SRC}: three documents d1 (a,b), d2 (a), d3 (b)")
