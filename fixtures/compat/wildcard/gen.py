#!/usr/bin/env python3
"""Writes the requests of fixtures/compat/wildcard/*.json (no responses).

    python3 fixtures/compat/wildcard/gen.py fixtures/compat/wildcard
    python3 fixtures/compat/record.py --url http://localhost:9200 fixtures/compat/wildcard/*.json

The corpus is 10,000 seeded access-log lines in a `wildcard` field, in five
bulks (so five segments), with a few awkward values: mixed case, non-ASCII,
a NUL byte, the characters a pattern treats as special, an empty value,
one very long line, and documents with no value. Responses come from stock
OpenSearch through record.py, never from this script.
"""
import json, sys, os

DOCS = 10_000
BULKS = 5
HEADERS = {"content-type": "application/json; charset=UTF-8"}
INDEX = "compat-wildcard"


def line(i):
    x = (i * 0x9E3779B97F4A7C15 ^ 0xD1B54A32D192ED03) & 0xFFFFFFFFFFFFFFFF
    def nxt(n):
        nonlocal x
        x ^= (x << 13) & 0xFFFFFFFFFFFFFFFF
        x ^= x >> 7
        x ^= (x << 17) & 0xFFFFFFFFFFFFFFFF
        return x % n
    methods = ["GET", "POST", "PUT", "DELETE", "get", "Post"]
    areas = ["api", "static", "admin", "checkout", "search", "Admin", "café"]
    return "%s /%s/%d/%d %d" % (
        methods[nxt(6)], areas[nxt(7)], nxt(5000), nxt(900), [200, 201, 301, 404, 500][nxt(5)])


def value(i):
    """The value of document i, or None for a document with no value."""
    special = {
        0: "", 1: "a", 2: "ab", 3: "abc", 4: "*", 5: "?", 6: "a*b?c", 7: "back\\slash",
        8: "dot.and+plus(paren)[br]{br}^caret$dollar|pipe", 9: "nul\u0000byte", 10: "café \U0001F600 done",
        11: "ERROR connection reset by peer", 12: "error Connection Reset", 13: "  padded  ",
        14: "tab\there", 15: "x" * 3000, 16: "İstanbul", 17: "Kelvin", 18: "ABC", 19: "abcabc",
    }
    if i in special:
        return special[i]
    if i % 97 == 50:
        return None
    return line(i)


def steps():
    out = []
    ok = {"status": 200, "headers": HEADERS}
    out.append({"name": "create", "request": {"method": "PUT", "path": "/" + INDEX, "body": {
        "settings": {"number_of_shards": 1, "number_of_replicas": 0},
        "mappings": {"properties": {"line": {"type": "wildcard"}, "n": {"type": "integer"}}}}},
        "response": ok})
    per = DOCS // BULKS
    for b in range(BULKS):
        nd = []
        for i in range(b * per, (b + 1) * per):
            nd.append({"index": {"_id": str(i)}})
            doc = {"n": i}
            v = value(i)
            if v is not None:
                doc["line"] = v
            nd.append(doc)
        out.append({"name": "bulk %d" % b, "request": {"method": "POST", "path": "/%s/_bulk" % INDEX, "query": {"refresh": "true", "filter_path": "errors"}, "ndjson": nd}})
    return out


def search(body):
    body = dict(body)
    body.update({"_source": False, "sort": [{"n": "asc"}], "size": 12, "track_total_hits": True})
    return {"method": "POST", "path": "/%s/_search" % INDEX, "body": body}


NORM = [{"pointer": "/body/took", "reason": "elapsed time"}]


def q(name, query):
    return {"name": name, "request": search({"query": query}), "normalise": NORM}


def queries():
    L = "line"
    w = lambda p, ci=False: {"wildcard": {L: ({"value": p, "case_insensitive": True} if ci else p)}}
    r = lambda p, ci=False, **kw: {"regexp": {L: dict({"value": p}, **({"case_insensitive": True} if ci else {}), **kw)}}
    t = lambda p, ci=False: {"term": {L: ({"value": p, "case_insensitive": True} if ci else p)}}
    pf = lambda p, ci=False: {"prefix": {L: ({"value": p, "case_insensitive": True} if ci else p)}}
    ts = lambda *v: {"terms": {L: list(v)}}
    out = []
    # wildcard
    for name, p in [
        ("leading star", "*checkout/42*"), ("trailing star", "GET /api/*"), ("question marks", "?ET /static/*"),
        ("suffix", "*500"), ("two stars", "*/api/*/1?? *"), ("star only", "*"), ("question only", "?"),
        ("two chars", "ab"), ("short with star", "ab*"), ("short middle", "*b*"), ("one char star", "*a*"),
        ("escaped star", "\\**"), ("escaped question", "a\\*b?c"), ("escaped backslash", "back\\\\slash"),
        ("special chars", "dot.and+plus(paren)[br]{br}^caret$dollar|pipe"), ("nul byte", "nul\u0000byte"), ("nul star", "*\u0000*"),
        ("non ascii", "*café*"), ("emoji", "*\U0001F600*"), ("uppercase only", "*ERROR*"), ("lowercase only", "*error*"),
        ("padded", "  padded  "), ("padded star", "* padded *"), ("tab", "*\there*"), ("long line", "x*x"), ("repeat", "abc*abc"),
        ("empty pattern", ""), ("no match", "zzz*zzz"), ("three stars", "***"), ("star question star", "*?*"),
        ("istanbul", "*stanbul"), ("kelvin", "*elvin"), ("digits", "*/4999/899 *"), ("status 404", "*404"),
    ]:
        out.append(q("wildcard: " + name, w(p)))
    for name, p in [("ci error", "*ERROR*"), ("ci get", "get /api/*"), ("ci abc", "ABC"), ("ci istanbul", "*İSTANBUL"), ("ci kelvin", "*KELVIN"),
                    ("ci cafe", "*CAFÉ*"), ("ci star", "*"), ("ci short", "A?")]:
        out.append(q("wildcard case-insensitive: " + name, w(p, True)))
    # term / terms / prefix
    for name, p in [("exact line", "ERROR connection reset by peer"), ("empty", ""), ("single", "a"), ("star", "*"), ("question", "?"),
                    ("case differs", "error connection reset by peer"), ("nul", "nul\u0000byte"), ("padded", "  padded  "), ("missing", "nothing here")]:
        out.append(q("term: " + name, t(p)))
    for name, p in [("ci differs", "error connection reset by peer"), ("ci abc", "abc"), ("ci istanbul", "istanbul")]:
        out.append(q("term case-insensitive: " + name, t(p, True)))
    out.append(q("terms: two", ts("a", "ab")))
    out.append(q("terms: empty string only", ts("")))
    out.append(q("terms: with empty", ts("", "abc")))
    out.append(q("terms: none", {"terms": {L: []}}))
    for name, p in [("api", "GET /api"), ("star in prefix", "*"), ("question in prefix", "?"), ("escaped", "a\\*"), ("empty", ""), ("one char", "G"),
                    ("space", " "), ("non ascii", "caf"), ("case differs", "get")]:
        out.append(q("prefix: " + name, pf(p)))
    out.append(q("prefix case-insensitive: get", pf("get", True)))
    # regexp
    for name, p in [("dot star", ".*"), ("contains", ".*checkout.*"), ("alternation", "(GET|PUT) /api/.*"), ("class repeat", "GET /[a-z]+/[0-9]{4}/.*"),
                    ("anchored short", "a.c"), ("optional", "ab?c?"), ("interval", "[0-9]{3} 404"), ("negated class", "[^ ]+"), ("empty", ""),
                    ("literal dot", "dot\\.and.*"), ("escaped star", "\\*"), ("nul", "nul.byte"), ("backslash", "back\\\\slash"),
                    ("complement", "~(GET.*)"), ("intersection", ".*checkout.*&.*404"), ("any string", "@"), ("empty language", "#")]:
        out.append(q("regexp: " + name, r(p)))
    out.append(q("regexp case-insensitive: error", r(".*ERROR.*", True)))
    out.append(q("regexp case-insensitive: abc", r("A.C", True)))
    out.append(q("regexp with flags NONE", r("a.c", flags="NONE")))
    out.append(q("regexp with flags ALL", r("a.c", flags="ALL")))
    out.append(q("regexp max_determinized_states", r(".*checkout.*", max_determinized_states=100)))
    # match, exists, bool
    out.append(q("match", {"match": {L: "GET /api/1/1 200"}}))
    out.append(q("exists", {"exists": {"field": L}}))
    out.append(q("bool must_not exists", {"bool": {"must_not": [{"exists": {"field": L}}]}}))
    out.append(q("bool mix", {"bool": {"must": [w("*checkout*")], "must_not": [w("*404")], "filter": [{"range": {"n": {"gte": 1000, "lt": 6000}}}]}}))
    out.append(q("constant_score", {"constant_score": {"filter": w("*search*")}}))
    out.append(q("query_string", {"query_string": {"default_field": L, "query": "*checkout*"}}))
    out.append(q("wildcard boost", {"wildcard": {L: {"value": "*500", "boost": 2.0}}}))
    return out


def refusals():
    out = []
    ok = None
    L = "line"
    def raw(name, method, path, body=None, query=None, took=False):
        req = {"method": method, "path": path}
        if body is not None:
            req["body"] = body
        if query:
            req["query"] = query
        step = {"name": name, "request": req}
        if took:
            step["normalise"] = NORM
        if name in ("range", "fuzzy", "sort"):
            step["normalise"] = [
                {"pointer": q, "reason": "a generated id"}
                for q in ("/body/error/caused_by/index_uuid", "/body/error/failed_shards/0/node",
                          "/body/error/failed_shards/0/reason/index_uuid", "/body/error/root_cause/0/index_uuid",
                          "/body/error/failed_shards/0/reason/caused_by/index_uuid")]
        return step
    s = "/%s/_search" % INDEX
    out.append(raw("range", "POST", s, {"query": {"range": {L: {"gte": "a", "lte": "z"}}}}))
    out.append(raw("fuzzy", "POST", s, {"query": {"fuzzy": {L: "abc"}}}))
    out.append(raw("match_phrase", "POST", s, {"query": {"match_phrase": {L: "GET /api"}}}, took=True))
    out.append(raw("sort", "POST", s, {"query": {"match_all": {}}, "sort": [{L: "asc"}], "size": 2}))
    out.append(raw("terms aggregation", "POST", s, {"size": 0, "aggs": {"a": {"terms": {"field": L}}}}, took=True))
    out.append(raw("cardinality aggregation", "POST", s, {"size": 0, "aggs": {"a": {"cardinality": {"field": L}}}}, took=True))
    out.append(raw("docvalue_fields", "POST", s, {"query": {"match_all": {}}, "docvalue_fields": [L], "size": 1, "sort": [{"n": "asc"}]}, took=True))
    out.append(raw("field_caps", "GET", "/%s/_field_caps" % INDEX, query={"fields": L}))
    out.append(raw("get mapping", "GET", "/%s/_mapping" % INDEX))
    return out


def mapping_cases():
    """One index a case: a mapping or a document stock treats in a way worth pinning."""
    out = []
    norm = [{"pointer": "/body/took", "reason": "elapsed time"}]
    def case(tag, mapping, docs, queries):
        idx = "compat-wildcard-" + tag
        steps = [{"name": tag + ": create", "request": {"method": "PUT", "path": "/" + idx, "body": {
            "settings": {"number_of_shards": 1, "number_of_replicas": 0}, "mappings": mapping}}}]
        if docs:
            nd = []
            for i, d in enumerate(docs):
                nd.append({"index": {"_index": idx, "_id": str(i)}})
                nd.append(d)
            steps.append({"name": tag + ": bulk", "request": {"method": "POST", "path": "/_bulk", "query": {"refresh": "true"}, "ndjson": nd},
                          "normalise": [{"pointer": "/body/took", "reason": "elapsed time"}, {"pointer": "/body/items/*/index/_seq_no", "reason": "write order"},
                                        {"pointer": "/body/items/*/index/_shards", "reason": "shard counts"}, {"pointer": "/body/items/*/index/_version", "reason": "version"},
                                        {"pointer": "/body/items/*/index/_primary_term", "reason": "primary term"}]})
        for qn, body in queries:
            b = dict(body)
            b.update({"_source": False, "sort": [{"n": "asc"}] if "sort" not in b else b["sort"], "size": 50, "track_total_hits": True})
            n = norm
            if tag == "doc-values-false" and qn == "docvalue_fields":
                # stock fails the search: an error body has no `took`, and carries generated ids
                n = [{"pointer": "/body/error/failed_shards/0/node", "reason": "a generated id"}]
            steps.append({"name": tag + ": " + qn, "request": {"method": "POST", "path": "/%s/_search" % idx, "body": b}, "normalise": n})
        return idx, steps
    cases = []
    cases.append(case("ignore-above", {"properties": {"line": {"type": "wildcard", "ignore_above": 5}, "n": {"type": "integer"}}},
                      [{"n": 0, "line": "short"}, {"n": 1, "line": "longer than five"}, {"n": 2, "line": "abc"}],
                      [("all", {"query": {"match_all": {}}}), ("star", {"query": {"wildcard": {"line": "*"}}}), ("long", {"query": {"wildcard": {"line": "*five"}}}),
                       ("exists", {"query": {"exists": {"field": "line"}}})]))
    cases.append(case("null-value", {"properties": {"line": {"type": "wildcard", "null_value": "NULL"}, "n": {"type": "integer"}}},
                      [{"n": 0, "line": None}, {"n": 1, "line": "x"}, {"n": 2}],
                      [("null term", {"query": {"term": {"line": "NULL"}}}), ("exists", {"query": {"exists": {"field": "line"}}}), ("star", {"query": {"wildcard": {"line": "*"}}})]))
    cases.append(case("null-value-ignore-above", {"properties": {"line": {"type": "wildcard", "null_value": "NULLNULL", "ignore_above": 4}, "n": {"type": "integer"}}},
                      [{"n": 0, "line": None}, {"n": 1, "line": "ok"}],
                      [("null term", {"query": {"term": {"line": "NULLNULL"}}}), ("exists", {"query": {"exists": {"field": "line"}}})]))
    cases.append(case("second-value", {"properties": {"line": {"type": "wildcard"}, "n": {"type": "integer"}}},
                      [{"n": 0, "line": ["a", "b"]}, {"n": 1, "line": ["only"]}, {"n": 2, "line": 12}, {"n": 3, "line": True}, {"n": 4, "line": {"o": 1}}],
                      [("all", {"query": {"match_all": {}}}), ("star", {"query": {"wildcard": {"line": "*"}}})]))
    cases.append(case("multi-field", {"properties": {"line": {"type": "wildcard", "fields": {"raw": {"type": "keyword"}}}, "n": {"type": "integer"}}},
                      [{"n": 0, "line": "Alpha"}, {"n": 1, "line": "beta"}],
                      [("sub keyword", {"query": {"term": {"line.raw": "Alpha"}}}), ("wildcard", {"query": {"wildcard": {"line": "*lph*"}}})]))
    cases.append(case("copy-to", {"properties": {"line": {"type": "wildcard", "copy_to": "all"}, "all": {"type": "keyword"}, "n": {"type": "integer"}}},
                      [{"n": 0, "line": "copied"}],
                      [("copied", {"query": {"term": {"all": "copied"}}})]))
    cases.append(case("doc-values-false", {"properties": {"line": {"type": "wildcard", "doc_values": False}, "n": {"type": "integer"}}},
                      [{"n": 0, "line": "Hello World"}, {"n": 1, "line": "hello there"}],
                      [("term", {"query": {"term": {"line": "Hello World"}}}), ("wildcard", {"query": {"wildcard": {"line": "*World"}}}),
                       ("order matters", {"query": {"wildcard": {"line": "*World*Hello*"}}}), ("regexp", {"query": {"regexp": {"line": ".*llo.*"}}}),
                       ("exists", {"query": {"exists": {"field": "line"}}}), ("docvalue_fields", {"query": {"match_all": {}}, "docvalue_fields": ["line"]})]))
    cases.append(case("unknown-parameter", {"properties": {"line": {"type": "wildcard", "analyzer": "standard"}}}, None, []))
    cases.append(case("normalizer", {"properties": {"line": {"type": "wildcard", "normalizer": "lowercase"}, "n": {"type": "integer"}}},
                      [{"n": 0, "line": "Hello World"}, {"n": 1, "line": ["Zed", "ALPHA"]}, {"n": 2, "line": "\u0130stanbul"}],
                      [("term", {"query": {"term": {"line": "HELLO WORLD"}}}), ("terms", {"query": {"terms": {"line": ["ZED"]}}}), ("terms lower", {"query": {"terms": {"line": ["zed"]}}}),
                       ("wildcard", {"query": {"wildcard": {"line": "HELLO*"}}}), ("prefix", {"query": {"prefix": {"line": "AL"}}}),
                       ("regexp", {"query": {"regexp": {"line": "[A-Z]+ .*"}}}), ("match", {"query": {"match": {"line": "ALPHA"}}}),
                       ("dotted I", {"query": {"wildcard": {"line": "i*"}}}), ("docvalue_fields", {"query": {"match_all": {}}, "docvalue_fields": ["line"]})]))
    cases.append(case("index-false", {"properties": {"line": {"type": "wildcard", "index": False}}}, None, []))
    return cases


def fixture(name, desc, steps, indices):
    return {"name": name, "description": desc,
            "cleanup": [{"method": "DELETE", "path": "/" + i, "query": {"ignore_unavailable": "true"}} for i in indices],
            "steps": steps}


def write(path, f):
    with open(path, "w") as fh:
        json.dump(f, fh, separators=(",", ":"), ensure_ascii=False)
        fh.write("\n")


def main():
    d = sys.argv[1]
    os.makedirs(d, exist_ok=True)
    base = steps()
    qs = queries()
    wq = [x for x in qs if x["name"].startswith("wildcard")]
    oq = [x for x in qs if not x["name"].startswith("wildcard")]
    write(os.path.join(d, "search-wildcard.json"), fixture(
        "wildcard field: wildcard queries over 10,000 lines",
        "wildcard queries, case sensitive and not, on a wildcard field of 10,000 seeded lines in five segments; each answer is the total and the first 12 ids by n.",
        base + wq, [INDEX]))
    write(os.path.join(d, "search-other.json"), fixture(
        "wildcard field: term, terms, prefix, regexp and compound queries over 10,000 lines",
        "term, terms, prefix, regexp, match, exists, bool, constant_score and query_string on the corpus of search-wildcard.json; each answer is the total and the first 12 ids by n.",
        base + oq, [INDEX]))
    # the same corpus after deletes, updates and a force merge
    mut = []
    dels = [{"delete": {"_id": str(i)}} for i in range(0, DOCS, 7)]
    ups = []
    for i in range(3, DOCS, 11):
        ups.append({"index": {"_id": str(i)}})
        ups.append({"n": i, "line": "UPDATED " + line(i + 1)})
    mut.append({"name": "delete every seventh", "request": {"method": "POST", "path": "/%s/_bulk" % INDEX, "query": {"refresh": "true", "filter_path": "errors"}, "ndjson": dels}})
    mut.append({"name": "update every eleventh from three", "request": {"method": "POST", "path": "/%s/_bulk" % INDEX, "query": {"refresh": "true", "filter_path": "errors"}, "ndjson": ups}})
    pick = [q for q in qs if q["name"] in (
        "wildcard: leading star", "wildcard: trailing star", "wildcard: star only", "wildcard: suffix", "wildcard: two chars", "wildcard: short middle",
        "wildcard case-insensitive: ci error", "term: exact line", "terms: two", "prefix: api", "regexp: contains", "regexp: alternation", "exists", "bool mix")]
    mut += [dict(p, name="after changes, " + p["name"]) for p in pick]
    mut.append(q("after changes, updated lines", w_updated()))
    write(os.path.join(d, "search-after-changes.json"), fixture(
        "wildcard field search after deletes and updates",
        "the corpus of search.json, then a bulk of deletes and a bulk of updates (new segments, deletes against old ones), searched again.",
        base + mut, [INDEX]))
    refused = refusals()
    write(os.path.join(d, "refusals.json"), fixture(
        "wildcard field refused and unsupported requests",
        "what stock does with range, fuzzy, phrase, sort, aggregations and docvalue_fields on a wildcard field, and its field_caps and mapping.",
        base[:2] + refused, [INDEX]))
    idxs, allsteps = [], []
    for idx, st in mapping_cases():
        idxs.append(idx)
        allsteps += st
    write(os.path.join(d, "mapping.json"), fixture(
        "wildcard field mapping parameters and value handling",
        "ignore_above, null_value, a second value, other JSON kinds, multi-fields, copy_to, and the parameters stock refuses.",
        allsteps, idxs))


def w_updated():
    return {"wildcard": {"line": "UPDATED*"}}


main()
