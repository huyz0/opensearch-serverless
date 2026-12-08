import sys, os, json, random
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from lib import *
K = "/_plugins/_knn"
T = "compat-radtrain"
random.seed(11)
vecs = [[round(random.uniform(-1, 1), 3) for _ in range(3)] for _ in range(300)]
nd = "".join(json.dumps(x) + "\n" for i, v in enumerate(vecs) for x in ({"index": {"_id": str(i)}}, {"v": v}))
def mdl(space, nlist):
    return {"training_index": T, "training_field": "v", "dimension": 3, "method": {"name": "ivf", "engine": "faiss", "space_type": space, "parameters": {"nlist": nlist, "nprobes": nlist}}}
def idx(name, model):
    return step("create " + name, "PUT", "/" + name, {"settings": {"index.knn": True, "number_of_shards": 1, "number_of_replicas": 0}, "mappings": {"properties": {"v": {"type": "knn_vector", "model_id": model}, "tag": {"type": "keyword"}}}})
def load(name):
    return step("index " + name, "POST", "/" + name + "/_bulk", raw="".join(json.dumps(x) + "\n" for i, v in enumerate(vecs[:40]) for x in ({"index": {"_id": str(i)}}, {"v": v, "tag": "a" if i % 2 else "b"})), query={"refresh": "true"}, ctype="application/x-ndjson")
def s(name, label, knn, size=40):
    return step(label, "POST", "/" + name + "/_search", {"size": size, "query": {"knn": {"v": dict({"vector": vecs[0]}, **knn)}}, "_source": False})
steps = [
 step("train l2", "POST", K + "/models/compat-rl2/_train", mdl("l2", 4)),
 step("l2 state", "GET", K + "/models/compat-rl2", poll=("/state", "created", 120)),
 step("train ip", "POST", K + "/models/compat-rip/_train", mdl("innerproduct", 4)),
 step("ip state", "GET", K + "/models/compat-rip", poll=("/state", "created", 120)),
 idx("compat-radl2", "compat-rl2"), load("compat-radl2"),
 idx("compat-radip", "compat-rip"), load("compat-radip"),
]
for n in ("compat-radl2", "compat-radip"):
    steps += [
     s(n, n + " top k", {"k": 5}, 5),
     s(n, n + " min_score 0.5", {"min_score": 0.5}),
     s(n, n + " min_score 0.9", {"min_score": 0.9}),
     s(n, n + " max_distance 0.5", {"max_distance": 0.5}),
     s(n, n + " max_distance 2", {"max_distance": 2}),
     s(n, n + " min_score with nprobes 1", {"min_score": 0.5, "method_parameters": {"nprobes": 1}}),
     s(n, n + " min_score with ef_search", {"min_score": 0.5, "method_parameters": {"ef_search": 10}}),
     s(n, n + " k with filter", {"k": 5, "filter": {"term": {"tag": "a"}}}, 5),
     s(n, n + " min_score with filter", {"min_score": 0.5, "filter": {"term": {"tag": "a"}}}),
     s(n, n + " max_distance with filter", {"max_distance": 2, "filter": {"term": {"tag": "a"}}}),
     s(n, n + " expand_nested_docs", {"k": 3, "expand_nested_docs": True}, 3),
     s(n, n + " rescore", {"k": 3, "rescore": True}, 3),
    ]
cl = [("DELETE", "/compat-rad*", None, {"ignore_unavailable": "true"}), ("DELETE", K + "/models/compat-rl2"), ("DELETE", K + "/models/compat-rip")]
VOL = ["index_uuid", "model_blob", "timestamp", "took", "_seq_no", "_primary_term", "training_index_size_in_kb", "last_updated_time", "node_id", "training_node_assignment"]
run(sys.argv[1:], "k-NN radial and filtered search over a model-mapped field", "Radial (min_score, max_distance), filtered and option searches over a knn_vector field mapped from a trained IVF model, for l2 and innerproduct, as the stock plugin 3.10.0 answers them.",
    steps, volatile=VOL, cleanup=cl,
    setup=[("DELETE", "/" + T, None, {"ignore_unavailable": "true"}), ("PUT", "/" + T, {"settings": {"index.knn": True, "number_of_shards": 1, "number_of_replicas": 0}, "mappings": {"properties": {"v": {"type": "knn_vector", "dimension": 3}}}}),
           ("POST", "/" + T + "/_bulk", None, {"refresh": "true"}, nd)],
    setup_note=f"index {T}: 300 documents with a 3-dimensional vector v from seed 11")
