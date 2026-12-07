import sys, os
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from lib import *
A = "/_plugins/_alerting"
SRC = "compat-cm-src"
sched = {"period": {"interval": 1, "unit": "MINUTES"}}
MON = {"type": "monitor", "name": "compat-cm-m1", "monitor_type": "query_level_monitor", "enabled": False, "schedule": sched,
       "inputs": [{"search": {"indices": [SRC], "query": {"size": 0, "query": {"match_all": {}}}}}],
       "triggers": [{"query_level_trigger": {"id": "trig-cm", "name": "t", "severity": "1", "condition": {"script": {"source": "true", "lang": "painless"}}, "actions": []}}]}
steps = [
 step("create monitor", "POST", A + "/monitors", MON, capture={"m": "/_id"}),
 step("execute it so an alert exists", "POST", A + "/monitors/{m}/_execute"),
 step("list its alerts", "GET", A + "/monitors/alerts", query={"monitorId": "{m}"}, capture={"al": "/alerts/0/id"}),
 step("comment on the alert", "POST", A + "/comments/{al}", {"content": "first comment"}, capture={"c1": "/_id"}),
 step("comment again", "POST", A + "/comments/{al}", {"content": "second comment"}, capture={"c2": "/_id"}),
 step("comment with no content", "POST", A + "/comments/{al}", {}),
 step("comment with empty content", "POST", A + "/comments/{al}", {"content": ""}),
 step("comment on a missing alert", "POST", A + "/comments/nope", {"content": "x"}),
 step("search all comments", "POST", A + "/comments/_search", {"query": {"match_all": {}}, "sort": [{"created_time": "asc"}]}),
 step("search comments of the alert", "POST", A + "/comments/_search", {"query": {"term": {"entity_id": "{al}"}}}),
 step("search comments by get", "GET", A + "/comments/_search"),
 step("search with size", "POST", A + "/comments/_search", {"query": {"match_all": {}}, "size": 1, "sort": [{"created_time": "desc"}]}),
 step("update a comment", "PUT", A + "/comments/{c1}", {"content": "edited"}),
 step("update with no content", "PUT", A + "/comments/{c1}", {}),
 step("update a missing comment", "PUT", A + "/comments/nope", {"content": "x"}),
 step("search after the update", "POST", A + "/comments/_search", {"query": {"match_all": {}}, "sort": [{"created_time": "asc"}]}),
 step("delete a comment", "DELETE", A + "/comments/{c2}"),
 step("delete it again", "DELETE", A + "/comments/{c2}"),
 step("delete a missing comment", "DELETE", A + "/comments/nope"),
 step("search after the delete", "POST", A + "/comments/_search", {"query": {"match_all": {}}}),
 step("the alert as listed", "GET", A + "/monitors/alerts", query={"monitorId": "{m}"}),
 step("legacy prefix search", "GET", "/_opendistro/_alerting/comments/_search"),
]
VOL = ["took", "_seq_no", "_primary_term", "enabled_time", "last_update_time", "execution_time", "start_time", "end_time", "period_start", "period_end", "last_run_context", "run_id", "trigger_run_result_id", "execution_id", "execution_start_time", "execution_end_time", "acknowledged_time", "last_notification_time", "created_time", "last_updated_time", "_version", "schema_version", "sort"]
run(sys.argv[1:], "alerting comments", "The stock Alerting plugin's alert comment routes: create, update, delete and search, with the validation messages. Generated ids are placeholders.",
    steps, volatile=VOL, patterns=[(r"\d{4}\.\d{2}\.\d{2}", "<n>.<n>.<n>")],
    cleanup=[("DELETE", "/" + SRC, None, {"ignore_unavailable": "true"})] + [("POST", "/" + i + "/_delete_by_query", {"query": {"match_all": {}}}, {"refresh": "true", "ignore_unavailable": "true"}) for i in (".opendistro-alerting-config", ".opendistro-alerting-alerts", ".opendistro-alerting-alert-history-write", ".opensearch-alerting-comments-history-write", ".opensearch-alerting-comments")],
    setup=[("PUT", "/" + SRC, {"settings": {"number_of_shards": 1, "number_of_replicas": 0}, "mappings": {"properties": {"city": {"type": "keyword"}}}}),
           ("POST", "/" + SRC + "/_bulk", None, {"refresh": "true"}, '{"index":{"_id":"0"}}\n{"city":"x"}\n')],
    setup_note=f"index {SRC}: one shard, one document")
