"""Exercise the migration report through its CLI."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


SCRIPT = Path(__file__).with_name("knn-template-migration.py")


def vector(**options):
    return {"type": "knn_vector", "dimension": 3, **options}


def index(properties, **mappings):
    return {"settings": {"index.knn": True},
            "mappings": {"properties": properties, **mappings}}


def run(document):
    return subprocess.run(
        [sys.executable, str(SCRIPT), "-"], input=json.dumps(document),
        capture_output=True, text=True, check=False,
    )


class MigrationTest(unittest.TestCase):
    def test_resolved_template_translates_nested_and_byte_fields(self):
        method = {"name": "hnsw", "space_type": "cosinesimil", "parameters": {"m": 8}}
        body = index(
            {"sections": {"type": "nested", "properties": {
                "v": vector(method=method), "title": {"type": "keyword"},
            }}, "byte_vector": vector(data_type="byte")},

        )
        body["aliases"] = {"example": {}}
        proc = run({"template": body, "overlapping": []})
        self.assertEqual(proc.returncode, 0, proc.stderr)
        result = json.loads(proc.stdout)
        self.assertEqual(len(result["changes"]), 2)
        expected = body
        method["engine"] = "lucene"
        expected["mappings"]["properties"]["byte_vector"]["method"] = {
            "name": "hnsw", "engine": "lucene",
        }
        self.assertEqual(result["candidate"], expected)
        second = run(result["candidate"])
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertEqual(json.loads(second.stdout)["changes"], [])

    def test_recorded_stock_faiss_create(self):
        fixture = SCRIPT.parents[1] / "fixtures/compat/knn-options/knn-mappings.json"
        steps = json.loads(fixture.read_text(encoding="utf-8"))["steps"]
        stock = next(step for step in steps if step["name"] == "create: faiss hnsw defaults")
        self.assertEqual(stock["response"]["status"], 200)
        proc = run(stock["request"]["body"])
        self.assertEqual(proc.returncode, 0, proc.stderr)
        method = json.loads(proc.stdout)["candidate"]["mappings"]["properties"]["v"]["method"]
        self.assertEqual(method, {"name": "hnsw", "engine": "lucene", "space_type": "l2"})

    def test_blockers_withhold_entire_candidate(self):
        cases = [
            (vector(model_id="trained"), "model_id"),
            (vector(store=True), "store"),
            (vector(method={"engine": "lucene"}), "HNSW"),
            (vector(mode="on_disk"), "mode"),
            (vector(compression_level="16x"), "compression_level"),
            (vector(data_type="binary"), "float and byte"),
            (vector(dimension=16001), "dimension"),
            (vector(dimension=True), "dimension"),
            (vector(method={"name": "ivf", "engine": "faiss"}), "HNSW"),
            (vector(method={"name": "hnsw", "unknown": True}), "method keys"),
            (vector(space_type="hamming"), "metric"),
            (vector(space_type="l2", method={"name": "hnsw", "space_type": "cosinesimil"}), "conflicting"),
            (vector(method={"name": "hnsw", "parameters": {"encoder": {"name": "flat"}}}), "encoder"),
            (vector(method={"name": "hnsw", "parameters": {"ef_search": 10}}), "ef_search"),
            (vector(method={"name": "hnsw", "parameters": {"m": 0}}), "positive"),
            (vector(method=None), "method must be an object"),
        ]
        for field, message in cases:
            with self.subTest(field=field):
                proc = run(index({"vector/1": field, "other": vector(dimension=16000)}))
                self.assertEqual(proc.returncode, 1, proc.stderr)
                result = json.loads(proc.stdout)
                self.assertIsNone(result["candidate"])
                self.assertEqual(result["blockers"][0]["path"], "/mappings/properties/vector~11")
                self.assertIn(message, result["blockers"][0]["reason"])
                self.assertEqual(len(result["changes"]), 1)

    def test_file_input_preserves_unicode(self):
        with tempfile.TemporaryDirectory() as directory:
            fixture = Path(directory) / "template.json"
            body = index({"café": vector()})
            fixture.write_text(json.dumps(body, ensure_ascii=False), encoding="utf-8-sig")
            proc = subprocess.run(
                [sys.executable, str(SCRIPT), str(fixture)],
                capture_output=True, text=True, check=False,
            )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        report = json.loads(proc.stdout)
        self.assertIn("café", report["candidate"]["mappings"]["properties"])

    def test_legacy_doc_wrapper_is_translated(self):
        body = index({"v": vector()})
        body["mappings"] = {"_doc": body["mappings"]}
        proc = run(body)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        report = json.loads(proc.stdout)
        self.assertEqual(report["changes"][0]["path"], "/mappings/_doc/properties/v")
        field = report["candidate"]["mappings"]["_doc"]["properties"]["v"]
        self.assertEqual(field["method"]["engine"], "lucene")

    def test_vector_multifield_is_blocked(self):
        proc = run(index({"title": {"type": "text", "fields": {"v": vector()}}}))
        self.assertEqual(proc.returncode, 1, proc.stderr)
        report = json.loads(proc.stdout)
        self.assertEqual(report["blockers"][0]["path"], "/mappings/properties/title/fields/v")
        self.assertIsNone(report["candidate"])

    def test_settings_and_unresolved_inputs(self):
        body = index({"v": vector()})
        for settings, message in [
            ({"index.knn": True, "knn": False}, "conflicting"),
            ({"index": {"knn": "yes"}}, "index.knn"),
            ({"index.knn": True, "index.knn.algo_param.ef_search": 10}, "index-level"),
        ]:
            body["settings"] = settings
            proc = run(body)
            self.assertEqual(proc.returncode, 1, proc.stderr)
            self.assertIn(message, proc.stdout)
        body["settings"] = {"index": {"knn": "true"}}
        self.assertEqual(run(body).returncode, 0)
        body["settings"] = {"knn": "true"}
        self.assertEqual(run(body).returncode, 0)
        self.assertEqual(run({"index_patterns": ["*"], "composed_of": ["base"]}).returncode, 2)
        proc = run(index({}, dynamic_templates=[{"v": {"mapping": {"type": "{custom}"}}}]))
        self.assertEqual(proc.returncode, 1, proc.stderr)
        self.assertIn("Resolve the dynamic mapping type", proc.stdout)
        proc = run(index({}, dynamic_templates=[{"v": {
            "match_pattern": "regex", "match": ".*", "mapping": vector(),
        }}]))
        self.assertEqual(proc.returncode, 1, proc.stderr)
        self.assertIn("Declare the dynamic template vector as an explicit property", proc.stdout)

    def test_stock_exact_templates_preserve_binary_vector_storage(self):
        fixture = SCRIPT.parents[1] / "fixtures/stock-plugins/exact-only-update-recording.json"
        stock_create = fixture.with_name("exact-only-recording.json")
        cases = json.loads(stock_create.read_text(encoding="utf-8"))["cases"]
        cases.extend(json.loads(fixture.read_text(encoding="utf-8"))["cases"])
        for name in ("/flat", "/flat-dv-false", "/implicit"):
            with self.subTest(name=name):
                case = next(case for case in cases if case["method"] == "PUT" and case["path"] == name)
                self.assertEqual(case["status"], 200)
                body = case["request"]
                proc = run({"template": body})
                self.assertEqual(proc.returncode, 0, proc.stdout)
                result = json.loads(proc.stdout)
                candidate = result["candidate"]
                self.assertEqual(candidate["mappings"], body["mappings"])
                field = candidate["mappings"]["properties"]["v"]
                self.assertNotIn("method", field)
                if name == "/implicit":
                    self.assertEqual(candidate["settings"]["index.knn"], False)
                    self.assertEqual([change["path"] for change in result["changes"]], ["/settings/index.knn"])
                else:
                    self.assertEqual(candidate["settings"], body["settings"])
                    self.assertEqual(result["changes"], [])
                again = run(candidate)
                self.assertEqual(again.returncode, 0, again.stdout)
                self.assertEqual(json.loads(again.stdout)["changes"], [])

    def test_ambiguous_duplicate_json_settings_are_refused(self):
        data = (
            '{"settings":{"index.knn":true,"index.knn":false},'
            '"mappings":{"properties":{"v":{"type":"knn_vector","dimension":3}}}}'
        )
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "template.json"
            path.write_text(data, encoding="utf-8-sig")
            for target in ("-", str(path)):
                with self.subTest(target=target):
                    proc = subprocess.run([sys.executable, str(SCRIPT), target], input=data,
                                          capture_output=True, text=True, check=False)
                    self.assertEqual(proc.returncode, 2, proc.stdout)
                    self.assertIn("Duplicate JSON key", proc.stderr)
                    self.assertEqual(proc.stdout, "")

    def test_only_templates_with_exact_vectors_get_an_explicit_default(self):
        body = {"settings": {"number_of_shards": 3}, "aliases": {"v-read": {}},
                "mappings": {"properties": {"group": {"properties": {"v": vector()}}}}}
        proc = run(body)
        self.assertEqual(proc.returncode, 0, proc.stdout)
        candidate = json.loads(proc.stdout)["candidate"]
        self.assertEqual(candidate["settings"], {"number_of_shards": 3, "index.knn": False})
        self.assertEqual(candidate["aliases"], body["aliases"])
        self.assertEqual(candidate["mappings"], body["mappings"])
        lexical = {"mappings": {"properties": {"name": {"type": "keyword"}}}}
        proc = run(lexical)
        self.assertEqual(proc.returncode, 0, proc.stdout)
        self.assertEqual(json.loads(proc.stdout)["candidate"], lexical)

    def test_exact_mode_withholds_incompatible_candidates(self):
        for options, message in [
            ({"model_id": "trained"}, "model_id"),
            ({"method": {"name": "hnsw"}}, "method"),
            ({"data_type": "byte"}, "float"),
            ({"space_type": "hamming"}, "metric"),
            ({"doc_values": "false"}, "boolean"),
        ]:
            with self.subTest(options=options):
                body = index({"v": vector(**options)})
                body["settings"] = {"index": {"knn": "false"}}
                proc = run(body)
                self.assertEqual(proc.returncode, 1, proc.stderr)
                result = json.loads(proc.stdout)
                self.assertIsNone(result["candidate"])
                self.assertEqual(result["blockers"][0]["path"], "/mappings/properties/v")
                self.assertIn(message, result["blockers"][0]["reason"])

if __name__ == "__main__":
    unittest.main()
