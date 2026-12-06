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
            ({}, "Enable index.knn"),
            ({"index": {"knn": "false"}}, "Enable index.knn"),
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


if __name__ == "__main__":
    unittest.main()
