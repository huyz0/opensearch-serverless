import sys, os, json, random
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from lib import *
random.seed(5)
D = 8
vecs = [[round(random.uniform(-1, 1), 3) for _ in range(D)] for _ in range(60)]
def mk(name, field, settings=None):
    s = {"index.knn": True, "number_of_shards": 1, "number_of_replicas": 0}; s.update(settings or {})
    return step("create " + name, "PUT", "/" + name, {"settings": s, "mappings": {"properties": {"v": field}}})
def vf(**kw):
    f = {"type": "knn_vector", "dimension": D}; f.update(kw); return f
def load(name):
    return step("index " + name, "POST", "/" + name + "/_bulk", raw="".join(json.dumps(x) + "\n" for i, v in enumerate(vecs) for x in ({"index": {"_id": str(i)}}, {"v": v})), query={"refresh": "true"}, ctype="application/x-ndjson")
def srch(name, label, knn, size=5):
    return step(label, "POST", "/" + name + "/_search", {"size": size, "query": {"knn": {"v": dict({"vector": vecs[0]}, **knn)}}, "_source": False})
cases = [
 ("compat-md1", vf(mode="on_disk")),
 ("compat-md2", vf(compression_level="16x")),
 ("compat-md3", vf(mode="in_memory")),
 ("compat-md4", vf(mode="on_disk", compression_level="8x")),
 ("compat-md5", vf(mode="in_memory", compression_level="4x")),
 ("compat-md6", vf(compression_level="1x")),
 ("compat-md7", vf(compression_level="3x")),
 ("compat-md8", vf(mode="bogus")),
 ("compat-md9", vf(mode="on_disk", method={"name": "hnsw", "engine": "faiss", "space_type": "l2"})),
 ("compat-md10", vf(mode="on_disk", space_type="innerproduct")),
 ("compat-md11", vf(compression_level="32x", space_type="cosinesimil")),
 ("compat-md12", vf(mode="on_disk", method={"name": "hnsw", "engine": "lucene", "space_type": "l2"})),
 ("compat-md13", vf(mode="on_disk", data_type="byte")),
 ("compat-md14", vf(compression_level="2x")),
 ("compat-md15", vf(method={"name": "hnsw", "engine": "faiss", "space_type": "l2", "parameters": {"encoder": {"name": "sq", "parameters": {"type": "fp16"}}}})),
 ("compat-md16", vf(method={"name": "hnsw", "engine": "faiss", "space_type": "l2", "parameters": {"encoder": {"name": "binary", "parameters": {"bits": 1}}}})),
]
steps = []
for n, f in cases:
    steps += [mk(n, f), step("mapping " + n, "GET", "/" + n + "/_mapping")]
for n in ("compat-md1", "compat-md2", "compat-md4", "compat-md14"):
    steps += [load(n), srch(n, n + " top5", {"k": 5}), srch(n, n + " rescore false", {"k": 5, "rescore": False}), srch(n, n + " rescore 2", {"k": 5, "rescore": {"oversample_factor": 2}}), srch(n, n + " radial", {"min_score": 0.3}, 60), srch(n, n + " ef_search", {"k": 5, "method_parameters": {"ef_search": 20}}), step("settings " + n, "GET", "/" + n + "/_settings")]
steps.append(step("stats", "GET", "/_plugins/_knn/stats/lucene_initialized,faiss_initialized"))
cl = [("DELETE", "/compat-md*", None, {"ignore_unavailable": "true"})]
VOL = ["index_uuid", "took", "creation_date", "uuid", "version"]
run(sys.argv[1:], "k-NN mode and compression_level", "knn_vector mode (in_memory, on_disk) and compression_level (1x to 32x): which mappings are accepted, what they echo, which are refused, and how an on_disk index searches.", steps, volatile=VOL, cleanup=cl, setup=[], setup_note="60 vectors of 8 dimensions from seed 5")
