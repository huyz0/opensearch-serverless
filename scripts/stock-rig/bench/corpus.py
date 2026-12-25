"""The bench's documents, mapping and queries, the same for every index it runs.

Everything is drawn from a seeded generator, so two runs with the same seed and
size send byte-identical bulk bodies and query bodies, and a hybrid and a stock
index hold the same documents. Nothing is read from or written to disk.

A document is small and log-like: a title of Zipf-distributed words, a keyword
category, an integer price, a date and a status. The queries cover what the
Rust reader serves and the shard wire carries (match, bool with a filter, a
range, a sort, terms and date_histogram aggregations) and are answered the same
way by any correct engine: they are compared on hit totals, sort values and
buckets, which do not depend on score ties or shard placement. Searches are sent with
`request_cache=false`: Java's shard request cache would answer repeated
`size: 0` searches from memory, which the hybrid engine has no twin of.
"""
import json
import random

WORDS = 2_000
CATEGORIES = [f"cat-{i:02d}" for i in range(40)]
STATUSES = ["ok", "warn", "error"]
# 2026-01-01T00:00:00Z in epoch milliseconds; documents span 90 days.
EPOCH_MS = 1_767_225_600_000
SPAN_MS = 90 * 86_400_000

MAPPING = {
    "properties": {
        "title": {"type": "text"},
        "category": {"type": "keyword"},
        "status": {"type": "keyword"},
        "price": {"type": "integer"},
        "ts": {"type": "date"},
    }
}


def vocabulary():
    """The fixed word list: `w0000` is the most frequent word."""
    return [f"w{i:04d}" for i in range(WORDS)]


def _zipf_cum_weights(n, s=1.1):
    """Cumulative Zipf weights, built once: `choices` with `weights=` would
    rebuild the running total on every call."""
    total, out = 0.0, []
    for rank in range(n):
        total += 1.0 / ((rank + 1) ** s)
        out.append(total)
    return out


class Corpus:
    """`size` documents drawn from `seed`; iterate `bulk_bodies` to index them."""

    def __init__(self, size, seed=7):
        self.size = size
        self.seed = seed
        self.words = vocabulary()
        self.cum_weights = _zipf_cum_weights(WORDS)

    def documents(self):
        """(id, source) for every document, in id order."""
        rng = random.Random(self.seed)
        for i in range(self.size):
            title = " ".join(rng.choices(self.words, cum_weights=self.cum_weights, k=rng.randint(4, 12)))
            yield f"d{i}", {
                "title": title,
                "category": CATEGORIES[rng.randrange(len(CATEGORIES))],
                "status": STATUSES[min(2, int(rng.expovariate(2.0)))],
                "price": rng.randint(1, 10_000),
                "ts": EPOCH_MS + rng.randrange(SPAN_MS),
            }

    def bulk_bodies(self, index, batch):
        """NDJSON `_bulk` bodies of at most `batch` documents each."""
        lines, count = [], 0
        for doc_id, source in self.documents():
            lines.append(json.dumps({"index": {"_index": index, "_id": doc_id}}))
            lines.append(json.dumps(source, separators=(",", ":")))
            count += 1
            if count == batch:
                yield count, "\n".join(lines) + "\n"
                lines, count = [], 0
        if count:
            yield count, "\n".join(lines) + "\n"


TEMPLATES = ("match_one", "match_two", "filtered_sort", "range_count", "terms_agg", "date_histogram")


def query(template, rng, words):
    """The `_search` body of one query of `template`, its words and bounds drawn
    from `rng`. Each body tracks total hits exactly, so totals compare."""
    common = words[: WORDS // 10]
    if template == "match_one":
        body = {"query": {"match": {"title": rng.choice(common)}}, "size": 10}
    elif template == "match_two":
        a, b = rng.sample(common, 2)
        body = {"query": {"match": {"title": {"query": f"{a} {b}", "operator": "and"}}}, "size": 10}
    elif template == "filtered_sort":
        body = {
            "query": {
                "bool": {
                    "must": [{"match": {"title": rng.choice(common)}}],
                    "filter": [{"term": {"category": rng.choice(CATEGORIES)}}],
                }
            },
            "sort": [{"price": "desc"}],
            "size": 10,
        }
    elif template == "range_count":
        low = rng.randint(1, 9_000)
        body = {"query": {"range": {"price": {"gte": low, "lt": low + 500}}}, "size": 0}
    elif template == "terms_agg":
        low = rng.randint(1, 8_000)
        body = {
            "query": {
                "bool": {
                    "filter": [
                        {"term": {"status": rng.choice(STATUSES)}},
                        {"range": {"price": {"gte": low, "lt": low + 2_000}}},
                    ]
                }
            },
            "aggs": {"by_category": {"terms": {"field": "category", "size": 50}}},
            "size": 0,
        }
    elif template == "date_histogram":
        body = {
            "query": {"match": {"title": rng.choice(common)}},
            "aggs": {"per_day": {"date_histogram": {"field": "ts", "fixed_interval": "1d"}}},
            "size": 0,
        }
    else:
        raise ValueError(f"unknown query template {template}")
    body["track_total_hits"] = True
    return body


WARMUP_SEED = 12


def queries(count, seed=11):
    """`count` (template, body) pairs, the templates in turn."""
    rng = random.Random(seed)
    words = vocabulary()
    return [(TEMPLATES[i % len(TEMPLATES)], query(TEMPLATES[i % len(TEMPLATES)], rng, words)) for i in range(count)]


def is_error(key):
    return bool(key) and key[0] == "error"


def answer_key(response):
    """What two engines must agree on for one query: the total, the hits'
    sort values (the same under id ties), the aggregation buckets (key and
    count), and that no shard failed or timed out. Scores, ids under ties and
    timings are left out. A response that is no complete answer is an error
    key."""
    if not isinstance(response, dict) or not isinstance(response.get("hits"), dict):
        return ("error", str(response)[:200])
    shards = response.get("_shards") or {}
    if shards.get("failed") or response.get("timed_out"):
        return ("error", f"partial: {shards.get('failed')} shards failed, timed_out {response.get('timed_out')}")
    total = response["hits"].get("total")
    total = total.get("value") if isinstance(total, dict) else total
    sorts = tuple(tuple(h.get("sort") or ()) for h in response["hits"].get("hits", []) if "sort" in h)
    aggs = []
    for name, agg in sorted((response.get("aggregations") or {}).items()):
        buckets = agg.get("buckets", [])
        aggs.append((name, tuple((str(b.get("key")), b.get("doc_count")) for b in buckets)))
    return (total, sorts, tuple(aggs))
