"""Report a conservative, offline k-NN migration for a resolved index body."""

import argparse
import json
import sys


def unique_object(entries):
    result = {}
    for name, value in entries:
        if name in result:
            raise ValueError(f"Duplicate JSON key: {name}")
        result[name] = value
    return result


def object_at(value, path):
    if not isinstance(value, dict):
        raise ValueError(f"{path} must be an object")
    return value


def blocker(field):
    for key in ("mode", "compression_level", "model_id", "store", "doc_values", "engine"):
        if key in field:
            return f"Review {key} and choose a supported native mapping."
    unknown = field.keys() - {"type", "dimension", "data_type", "space_type", "method", "meta"}
    if unknown:
        return f"Review unsupported vector field keys: {sorted(unknown)}."
    if field.get("data_type", "float") not in ("float", "byte"):
        return "Only float and byte vector fields can be translated."
    if not valid_dimension(field):
        return "Supply an integer dimension between 1 and 16000."
    method = object_at(field.get("method", {}), "method")
    if method.get("name", "hnsw" if "method" not in field else None) != "hnsw" or method.get("engine", "faiss") not in (
        "faiss", "lucene"
    ):
        return "Choose a supported HNSW method and engine."
    if method.keys() - {"name", "engine", "space_type", "parameters"}:
        return "Review unsupported method keys."
    spaces = [obj["space_type"] for obj in (field, method) if "space_type" in obj]
    if any(space not in ("l2", "cosinesimil", "innerproduct") for space in spaces):
        return "Choose a Lucene metric: l2, cosinesimil or innerproduct."
    if len(spaces) == 2 and spaces[0] != spaces[1]:
        return "Resolve the conflicting field and method metrics."
    params = object_at(method.get("parameters", {}), "method.parameters")
    for key, value in params.items():
        if key not in ("m", "ef_construction"):
            return f"Review method parameter {key}; it cannot be carried over."
        if type(value) is not int or not 1 <= value <= 2147483647:
            return f"{key} must be a positive 32-bit integer."
    return None


def valid_dimension(field):
    dimension = field.get("dimension")
    return type(dimension) is int and 1 <= dimension <= 16000


def exact_blocker(field):
    unknown = field.keys() - {"type", "dimension", "data_type", "space_type", "doc_values", "meta"}
    if unknown:
        return f"Review unsupported exact-only vector field keys: {sorted(unknown)}."
    if field.get("data_type", "float") != "float":
        return "Only float vector fields can use exact-only storage."
    if not valid_dimension(field):
        return "Supply an integer dimension between 1 and 16000."
    if field.get("space_type", "l2") not in ("l2", "l1", "linf", "cosinesimil", "innerproduct"):
        return "Choose a supported float metric for exact scoring."
    if "doc_values" in field and not isinstance(field["doc_values"], bool):
        return "doc_values must be a boolean."
    return None


def knn_flag(value):
    if value is True or value == "true":
        return True
    if value is False or value == "false":
        return False
    return None


def pointer(name):
    return name.replace("~", "~0").replace("/", "~1")


def vector_fields(mapping, path, context=None):
    for key in ("properties", "fields"):
        children = object_at(mapping.get(key, {}), f"{path}/{key}")
        for name, child in children.items():
            location = f"{path}/{key}/{pointer(name)}"
            child = object_at(child, location)
            child_context = "multi-field" if key == "fields" else context
            yield from vector_fields(child, location, child_context)
    templates = mapping.get("dynamic_templates", [])
    if not isinstance(templates, list):
        raise ValueError(f"{path}/dynamic_templates must be a list")
    for index, template in enumerate(templates):
        location = f"{path}/dynamic_templates/{index}"
        for name, rule in object_at(template, location).items():
            rule = object_at(rule, location)
            if "mapping" in rule:
                location_field = f"{location}/{pointer(name)}/mapping"
                field = object_at(rule["mapping"], location_field)
                yield from vector_fields(field, location_field, "dynamic template")
    field_type = mapping.get("type")
    if field_type == "knn_vector":
        yield path, mapping, context
    elif context == "dynamic template" and isinstance(field_type, str) and "{" in field_type:
        yield path, None, context



def migration_report(source):
    source = object_at(source, "input")
    body = object_at(source.get("template", source), "index body")
    if "mappings" not in body or body.keys() - {"mappings", "settings", "aliases"}:
        raise ValueError("Supply a resolved create-index body or a simulate API response")
    mapping_path = "/mappings"
    mappings = object_at(body["mappings"], mapping_path)
    if mappings.keys() == {"_doc"}:
        mapping_path += "/_doc"
        mappings = object_at(mappings["_doc"], mapping_path)
    settings = object_at(body.get("settings", {}), "settings")
    index = object_at(settings.get("index", {}), "settings.index")
    knn_keys = ((settings, "index.knn"), (settings, "knn"), (index, "knn"))
    modes = {knn_flag(obj[key]) for obj, key in knn_keys if key in obj}
    ann = modes == {True}
    implicit_exact = False
    tuning = any(key.startswith(("index.knn.", "knn.")) for key in settings) or any(
        key.startswith("knn.") for key in index
    )
    result = {"changes": [], "blockers": [], "candidate": None}
    for path, field, context in vector_fields(mappings, mapping_path):
        if None in modes or len(modes) > 1:
            reason = "Resolve invalid or conflicting index.knn settings."
        elif field is None:
            reason = "Resolve the dynamic mapping type before translating."
        elif context:
            reason = f"Declare the {context} vector as an explicit property before migrating."
        elif tuning:
            reason = "Review stock index-level k-NN settings before translating."
        else:
            try:
                reason = blocker(field) if ann else exact_blocker(field)
            except ValueError as error:
                reason = str(error)
        if reason:
            result["blockers"].append({"path": path, "reason": reason})
            continue
        if not ann:
            implicit_exact |= not modes
            continue
        method = field.get("method", {})
        if method.get("engine") != "lucene":
            field["method"] = dict(method, name="hnsw", engine="lucene")
            result["changes"].append({
                "path": path,
                "reason": "Select Lucene HNSW and validate score, recall and resource use.",
            })
    if not result["blockers"]:
        if implicit_exact:
            body.setdefault("settings", {})["index.knn"] = False
            result["changes"].append({
                "path": "/settings/index.knn",
                "reason": "Keep exact-only vector storage with index.knn set to false.",
            })
        result["candidate"] = body
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("input", help="Resolved stock JSON file, or - for stdin")
    args = parser.parse_args()
    try:
        if args.input == "-":
            source = json.load(sys.stdin.buffer, object_pairs_hook=unique_object)
        else:
            with open(args.input, encoding="utf-8-sig") as stream:
                source = json.load(stream, object_pairs_hook=unique_object)
        report = migration_report(source)
    except (OSError, ValueError, RecursionError) as error:
        parser.exit(2, f"{parser.prog}: {error}\n")
    print(json.dumps(report, indent=2))
    return int(bool(report["blockers"]))


if __name__ == "__main__":
    sys.exit(main())
