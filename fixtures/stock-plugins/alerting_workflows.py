import sys, os
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from lib import *
A = "/_plugins/_alerting"
SRC = "compat-wf-src"
sched = {"period": {"interval": 1, "unit": "MINUTES"}}
def qmon(name, cond="true", **kw):
    m = {"type": "monitor", "name": name, "monitor_type": "query_level_monitor", "enabled": False, "schedule": sched,
         "inputs": [{"search": {"indices": [SRC], "query": {"size": 0, "query": {"match_all": {}}}}}],
         "triggers": [{"query_level_trigger": {"id": "trig-" + name, "name": "t", "severity": "1", "condition": {"script": {"source": cond, "lang": "painless"}}, "actions": []}}]}
    m.update(kw); return m
NEVER = "ctx.results[0].hits.total.value > 100"
def delegates(*ids):
    return [{"composite_input": {"sequence": {"delegates": [{"order": i + 1, "monitor_id": m} for i, m in enumerate(ids)]}}}]
def chained(tid, source, severity="1"):
    return {"chained_alert_trigger": {"id": tid, "name": tid, "severity": severity, "condition": {"script": {"source": source, "lang": "painless"}}, "actions": []}}
def wf(name, ids=("{m1}", "{m2}"), triggers=None, **kw):
    w = {"name": name, "enabled": False, "schedule": sched, "workflow_type": "composite", "inputs": delegates(*ids),
         "triggers": triggers if triggers is not None else [chained("ct-and", "monitor[id={m1}] && monitor[id={m2}]")]}
    w.update(kw); return w
OR = [chained("ct-or", "monitor[id={m1}] || monitor[id={m2}]", "2")]
steps = [
 step("create monitor m1 (always triggers)", "POST", A + "/monitors", qmon("m1"), capture={"m1": "/_id"}),
 step("create monitor m2 (never triggers)", "POST", A + "/monitors", qmon("m2", NEVER), capture={"m2": "/_id"}),
 step("create monitor m3 (always triggers)", "POST", A + "/monitors", qmon("m3"), capture={"m3": "/_id"}),
 step("create workflow", "POST", A + "/workflows", wf("compat-wf1"), capture={"w1": "/_id"}),
 step("get workflow", "GET", A + "/workflows/{w1}"),
 step("get missing workflow", "GET", A + "/workflows/nope"),
 step("create workflow with an or trigger", "POST", A + "/workflows", wf("compat-wf-or", triggers=OR), capture={"wor": "/_id"}),
 step("create workflow with a negated trigger", "POST", A + "/workflows", wf("compat-wf-not", triggers=[chained("ct-not", "monitor[id={m1}] && !monitor[id={m2}]")]), capture={"wnot": "/_id"}),
 step("create workflow with two triggers", "POST", A + "/workflows", wf("compat-wf-two", triggers=[chained("ct-a", "monitor[id={m1}]"), chained("ct-b", "monitor[id={m2}]", "3")]), capture={"wtwo": "/_id"}),
 step("create workflow with no triggers", "POST", A + "/workflows", wf("compat-wf-none", triggers=[]), capture={"wnone": "/_id"}),
 step("create workflow with the same name", "POST", A + "/workflows", wf("compat-wf1"), capture={"wdup": "/_id"}),
 step("create workflow with a trigger over a non delegate", "POST", A + "/workflows", wf("compat-wf-nd", triggers=[chained("ct-nd", "monitor[id={m3}]")]), capture={"wnd": "/_id"}),
 step("create workflow with a bad severity", "POST", A + "/workflows", wf("compat-wf-sev", triggers=[chained("ct-sev", "monitor[id={m1}]", "9")]), capture={"wsev": "/_id"}),
 step("create workflow with a bad script", "POST", A + "/workflows", wf("compat-wf-bad", triggers=[chained("ct-bad", "monitor[id={m1}] &&")]), capture={"wbad": "/_id"}),
 step("create workflow with an unknown delegate", "POST", A + "/workflows", wf("compat-wf-unk", ids=("nope",))),
 step("create workflow with a duplicate order", "POST", A + "/workflows", wf("compat-wf-order", inputs=[{"composite_input": {"sequence": {"delegates": [{"order": 1, "monitor_id": "{m1}"}, {"order": 1, "monitor_id": "{m2}"}]}}}])),
 step("create workflow with a duplicate delegate", "POST", A + "/workflows", wf("compat-wf-dd", ids=("{m1}", "{m1}"))),
 step("create workflow with no delegates", "POST", A + "/workflows", wf("compat-wf-empty", ids=())),
 step("create workflow with no inputs", "POST", A + "/workflows", wf("compat-wf-noin", inputs=[])),
 step("create workflow without a name", "POST", A + "/workflows", {k: v for k, v in wf("x").items() if k != "name"}),
 step("create workflow with an unknown type", "POST", A + "/workflows", wf("compat-wf-type", workflow_type="nope")),
 step("create workflow with a bad schedule unit", "POST", A + "/workflows", wf("compat-wf-unit", schedule={"period": {"interval": 1, "unit": "FORTNIGHTS"}})),
 step("create workflow with a cron schedule", "POST", A + "/workflows", wf("compat-wf-cron", schedule={"cron": {"expression": "0 * * * *", "timezone": "UTC"}}), capture={"wcron": "/_id"}),
 step("update workflow", "PUT", A + "/workflows/{w1}", wf("compat-wf1-renamed")),
 step("update with stale seq_no", "PUT", A + "/workflows/{w1}", wf("compat-wf1-stale"), {"if_seq_no": "0", "if_primary_term": "1"}),
 step("update missing workflow", "PUT", A + "/workflows/nope", wf("compat-wf1-missing")),
 step("delete a monitor that is a delegate", "DELETE", A + "/monitors/{m1}"),
 step("execute workflow dry run", "POST", A + "/workflows/{w1}/_execute", {}, {"dryrun": "true"}),
 step("execute workflow", "POST", A + "/workflows/{w1}/_execute", {}),
 step("execute workflow with an or trigger dry run", "POST", A + "/workflows/{wor}/_execute", {}, {"dryrun": "true"}),
 step("execute workflow with an or trigger", "POST", A + "/workflows/{wor}/_execute", {}),
 step("chained alerts after the run", "GET", A + "/monitors/alerts", None, {"workflowIds": "{wor}"}, capture={"dalert": "/alerts/0/associated_alert_ids/0"}),
 step("execute the or workflow again", "POST", A + "/workflows/{wor}/_execute", {}),
 step("chained alerts after the second run", "GET", A + "/monitors/alerts", None, {"workflowIds": "{wor}"}, capture={"calert": "/alerts/0/id"}),
 step("execute workflow with a negated trigger", "POST", A + "/workflows/{wnot}/_execute", {}),
 step("execute workflow with two triggers", "POST", A + "/workflows/{wtwo}/_execute", {}),
 step("execute workflow with no triggers", "POST", A + "/workflows/{wnone}/_execute", {}),
 step("execute missing workflow", "POST", A + "/workflows/nope/_execute", {}),
 step("acknowledge a chained alert", "POST", A + "/workflows/{wor}/_acknowledge/alerts", {"alerts": ["{calert}"]}),
 step("acknowledge it again", "POST", A + "/workflows/{wor}/_acknowledge/alerts", {"alerts": ["{calert}"]}),
 step("acknowledge an unknown alert", "POST", A + "/workflows/{wor}/_acknowledge/alerts", {"alerts": ["nope"]}),
 step("chained alerts after the acknowledge", "GET", A + "/monitors/alerts", None, {"workflowIds": "{wor}"}),
 step("execute the or workflow after the acknowledge", "POST", A + "/workflows/{wor}/_execute", {}),
 step("delete workflow", "DELETE", A + "/workflows/{w1}"),
 step("get deleted workflow", "GET", A + "/workflows/{w1}"),
 step("delete missing workflow", "DELETE", A + "/workflows/nope"),
 step("delete workflow with its delegates", "DELETE", A + "/workflows/{wor}", None, {"deleteDelegateMonitors": "true"}),
 step("get a deleted delegate", "GET", A + "/monitors/{m1}"),
 step("get a delegate of another workflow", "GET", A + "/monitors/{m3}"),
 step("chained alerts of a deleted workflow", "GET", A + "/monitors/alerts", None, {"workflowIds": "{wor}"}),
 step("delete workflow keeping its delegates", "DELETE", A + "/workflows/{wnot}"),
 step("get a kept delegate", "GET", A + "/monitors/{m2}"),
]
EXPRS = [("negated", "!monitor[id={m1}]"), ("negated never", "!monitor[id={m2}]"), ("parens", "(monitor[id={m1}] || monitor[id={m2}]) && monitor[id={m1}]"),
         ("equals true", "monitor[id={m1}] == true"), ("unknown monitor", "monitor[id=zzz]"), ("a bare boolean", "true"), ("a comparison", "1 == 1"), ("a name", "monitor[name=m1]"), ("spaces", "monitor[ id = {m1} ]  &&  monitor[id={m3}]")]
for i, (label, src) in enumerate(EXPRS):
    steps += [
     step("expression %s: create" % label, "POST", A + "/workflows", wf("compat-wf-x%d" % i, ids=("{m1}", "{m2}", "{m3}"), triggers=[chained("cx", src)]), capture={"wx%d" % i: "/_id"}),
     step("expression %s: dry run" % label, "POST", A + "/workflows/{wx%d}/_execute" % i, {}, {"dryrun": "true"}),
     step("expression %s: run" % label, "POST", A + "/workflows/{wx%d}/_execute" % i, {}),
     step("expression %s: delete" % label, "DELETE", A + "/workflows/{wx%d}" % i),
    ]
VOL = ["took", "_seq_no", "_primary_term", "enabled_time", "last_update_time", "execution_time", "start_time", "end_time", "period_start", "period_end", "last_run_context", "run_id", "trigger_run_result_id", "execution_id", "execution_start_time", "execution_end_time", "acknowledged_time", "last_notification_time", "max_score", "_score", "id"]
run(sys.argv[1:], "alerting workflows", "The stock Alerting plugin's workflow routes: create, read, update, delete, execute, chained alerts and their acknowledge, with the validation messages. Generated ids are placeholders.",
    steps, volatile=VOL,
    cleanup=[("DELETE", "/" + SRC, None, {"ignore_unavailable": "true"})] + [("POST", "/" + i + "/_delete_by_query", {"query": {"match_all": {}}}, {"refresh": "true", "ignore_unavailable": "true"}) for i in (".opendistro-alerting-config", ".opendistro-alerting-alerts", ".opendistro-alerting-alert-history-write")],
    setup=[("PUT", "/" + SRC, {"settings": {"number_of_shards": 1, "number_of_replicas": 0}, "mappings": {"properties": {"city": {"type": "keyword"}}}}),
           ("POST", "/" + SRC + "/_bulk", None, {"refresh": "true"}, '{"index":{"_id":"0"}}\n{"city":"x"}\n')],
    setup_note=f"index {SRC}: one shard, one document")
