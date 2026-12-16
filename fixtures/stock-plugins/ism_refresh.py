import sys, os
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from lib import *
R = "/_plugins/_refresh_search_analyzers"
steps = [
 step("one index", "POST", R + "/ra-s1"),
 step("three shards", "POST", R + "/ra-s3"),
 step("two indices", "POST", R + "/ra-s1,ra-s3"),
 step("an alias", "POST", R + "/ra-al"),
 step("a missing index", "POST", R + "/ra-nope"),
 step("one missing among two", "POST", R + "/ra-s1,ra-nope"),
 step("no index", "POST", R),
 step("legacy prefix", "POST", "/_opendistro/_refresh_search_analyzers/ra-s1"),
 step("get is not allowed", "GET", R + "/ra-s1"),
 step("a wildcard", "POST", R + "/ra-s*"),
]
run(sys.argv[1:], "ism refresh search analyzers", "The stock Index Management plugin's refresh of search analyzers over indices that have none to refresh: its answer shape, the shard counts, alias expansion and the errors. A wildcard is served by stock and refused by this node.",
    steps, volatile=[],
    cleanup=[("DELETE", "/ra-s1,ra-s3", None, {"ignore_unavailable": "true"})],
    setup=[("PUT", "/ra-s1", {"settings": {"number_of_shards": 1, "number_of_replicas": 0}}),
           ("PUT", "/ra-s3", {"settings": {"number_of_shards": 3, "number_of_replicas": 0}}),
           ("POST", "/_aliases", {"actions": [{"add": {"index": "ra-s3", "alias": "ra-al"}}]})],
    setup_note="ra-s1: one shard; ra-s3: three shards, aliased as ra-al; no replicas")
