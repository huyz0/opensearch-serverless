#!/usr/bin/env python3
"""Crate dependencies point downward only, and node modes never share a crate.

Layers. Each workspace crate has a layer; a crate may depend only on crates in
a lower layer, so crates in the same layer (reader and writer) never depend on
each other. A crate missing from LAYERS fails, so a new crate is placed on
purpose. Crates in DEV_ONLY (test helpers) may appear only as dev-dependencies,
and there any crate may name them, whatever its layer: a test helper is never
compiled into a shipped build, so it cannot make a shipped cycle.

Families (ADR 0218, "Crate layout and dependency families"). Each crate is
core, serverless, stock or root. core depends on core only; serverless on core
and serverless; stock on core and stock. Dev-dependencies count too, except for
root crates. A stock crate lives in crates/stock-<name>/ as oss-stock-<name>,
and only there. Root crates (oss-node, oss-compat) name a stock crate only as
an optional dependency enabled by their `stock` feature alone, and `default`
never reaches `stock`, so a default build of the workspace compiles no stock
code.

Crates in STANDALONE are meant to move to their own repository: no manifest
anywhere under them (benches and fuzz packages included) may name a workspace
crate or a path outside the crate, in any section, dev-only or not.

Dependencies are read from [dependencies], [dev-dependencies] and
[build-dependencies], their [target.<cfg>.*] forms, `[dependencies.<name>]`
tables and dotted keys, under the name `package =` gives. Cannot catch: a
dependency through a non-workspace crate.
"""
import re
import sys

from checklib import ROOT, report

# name: (layer, family). A stock crate's family must also match its name.
LAYERS = {
    "oss-types": (0, "core"),
    "oss-mem": (0, "core"),
    "oss-obs": (0, "core"),
    "oss-anomaly": (0, "core"),
    "oss-testkit": (0, "core"),
    "chunkjson": (0, "core"),
    "oss-xmldsig": (0, "core"),
    "oss-ext": (0, "core"),
    "oss-x500": (0, "core"),
    "oss-blob": (1, "core"),
    "oss-rest": (1, "core"),
    "oss-query": (1, "core"),
    "oss-transport": (1, "core"),
    "oss-ext-wasm": (1, "core"),
    "oss-ext-native": (1, "core"),
    "oss-ext-grpc": (1, "core"),
    "oss-plugin-sdk": (1, "core"),
    "oss-edge": (2, "core"),
    "oss-doc": (2, "core"),
    "oss-ml": (3, "core"),
    "oss-shard-engine": (3, "core"),
    "oss-search": (3, "core"),
    "oss-format": (1, "serverless"),
    "oss-meta": (2, "serverless"),
    "oss-cluster": (2, "serverless"),
    "oss-quorum-log": (2, "serverless"),
    "oss-state": (2, "serverless"),
    "oss-reader": (4, "serverless"),
    "oss-writer": (4, "serverless"),
    "oss-janitor": (4, "serverless"),
    "oss-replication": (4, "serverless"),
    "oss-coordinator": (5, "serverless"),
    "oss-stock-cluster-state": (2, "stock"),
    "oss-stock-coordination": (2, "stock"),
    "oss-stock-wire": (2, "stock"),
    "oss-stock-tls": (2, "stock"),
    "oss-stock-allocation": (3, "stock"),
    "oss-stock-mapping": (3, "stock"),
    "oss-stock-manager": (4, "stock"),
    "oss-stock-metadata": (4, "stock"),
    "oss-stock-leader": (5, "stock"),
    "oss-stock-engine": (4, "stock"),
    "oss-node": (6, "root"),
    "oss-compat": (7, "root"),
}
DEV_ONLY = {"oss-testkit"}
STANDALONE = ["crates/chunkjson", "crates/xmldsig"]
STOCK_PREFIX = "oss-stock-"
MAY_USE = {"core": {"core"}, "serverless": {"core", "serverless"}, "stock": {"core", "stock"}}
DEP_SECTION = re.compile(r"^(?:target\.(?:'[^']*'|\"[^\"]*\"|[^.\]]+)\.)?(dependencies|dev-dependencies|build-dependencies)(?:\.([A-Za-z0-9_-]+))?$")
HEADER = re.compile(r"^\[([^\[\]]+)\]\s*(#.*)?$")
KEY = re.compile(r"^([A-Za-z0-9_-]+)(\.[A-Za-z0-9_.-]+)?\s*=\s*(.*)$")
PACKAGE = re.compile(r'package\s*=\s*"([^"]+)"')
OPTIONAL = re.compile(r"optional\s*=\s*true")
PATH_DEP = re.compile(r'path\s*=\s*"([^"]+)"')


def logical_lines(text):
    """Lines with comments cut, an inline table or array joined to one line."""
    out, buf, depth = [], "", 0
    for raw in text.splitlines():
        line = re.sub(r"\s+#.*$|^#.*$", "", raw).strip()
        if not line and not buf:
            continue
        buf = f"{buf} {line}" if buf else line
        depth += line.count("{") + line.count("[") - line.count("}") - line.count("]")
        if depth <= 0 or HEADER.match(buf):
            out.append(buf)
            buf, depth = "", 0
    if buf:
        out.append(buf)
    return out


def read_manifest(text):
    """(package name, deps as (section, dep name, its text), features as name -> text)."""
    name, deps, features = None, {}, {}
    table = ""
    for line in logical_lines(text):
        m = HEADER.match(line)
        if m:
            table = m.group(1).strip()
            sec = DEP_SECTION.match(table)
            if sec and sec.group(2):
                deps[(sec.group(1), sec.group(2))] = ""
            continue
        key = KEY.match(line)
        if not key:
            continue
        k, dotted, value = key.group(1), key.group(2), key.group(3)
        if table == "package" and k == "name":
            name = value.strip().strip('"')
        elif table == "features":
            features[k] = value
        sec = DEP_SECTION.match(table)
        if sec and sec.group(2):
            deps[(sec.group(1), sec.group(2))] += f" {k}{dotted or ''} = {value}"
        elif sec:
            deps[(sec.group(1), k)] = deps.get((sec.group(1), k), "") + f" {(dotted or '')[1:]} = {value}"
    out = []
    for (section, key_name), body in deps.items():
        pkg = PACKAGE.search(body)
        out.append((section, pkg.group(1) if pkg else key_name, body))
    return name, out, features


def reaches(features, start, target):
    """Whether feature `start` enables feature `target`, directly or through others."""
    seen, todo = set(), [start]
    while todo:
        f = todo.pop()
        if f in seen:
            continue
        seen.add(f)
        if f == target:
            return True
        todo.extend(n for n in re.findall(r'"([^"/:]+)"', features.get(f, "")) if n in features)
    return False


def family_hits(name, fam, deps, features):
    """What the family rules say about one crate."""
    hits = []
    for section, dep, body in deps:
        dep_fam = LAYERS.get(dep, (None, None))[1]
        if fam in MAY_USE and dep_fam and dep_fam not in MAY_USE[fam]:
            hits.append(f"{name} ({fam}) depends on {dep} ({dep_fam}) in [{section}]: a {fam} crate uses only "
                        f"{' and '.join(sorted(MAY_USE[fam]))} crates; move shared code down into a core crate")
        if fam == "root" and dep_fam == "stock" and section != "dev-dependencies" and not OPTIONAL.search(body):
            hits.append(f"{name} depends on {dep} without `optional = true`: stock crates build only with the `stock` feature")
    if fam == "root":
        for feat, value in features.items():
            if feat != "stock" and re.search(r'"(dep:)?' + re.escape(STOCK_PREFIX), value):
                hits.append(f"{name}: feature `{feat}` enables a stock crate; only the `stock` feature may")
        if "default" in features and reaches(features, "default", "stock"):
            hits.append(f"{name}: the `default` feature reaches `stock`; a default build compiles no stock code")
    return hits


def main():
    hits = []
    manifests = [m for m in sorted(ROOT.glob("crates/*/Cargo.toml"))]
    for manifest in manifests:
        rel = manifest.relative_to(ROOT).as_posix()
        name, deps, features = read_manifest(manifest.read_text(encoding="utf-8"))
        if name not in LAYERS:
            hits.append(f"{rel}: crate {name} has no layer and family in LAYERS in check-layering.py")
            continue
        layer, fam = LAYERS[name]
        folder = manifest.parent.name
        stock = fam == "stock"
        if not (stock == name.startswith(STOCK_PREFIX) == folder.startswith("stock-")) or (stock and name != "oss-" + folder):
            hits.append(f"{rel}: crate {name} in folder crates/{folder}/ (family {fam}): a stock crate is "
                        "crates/stock-<name>/ named oss-stock-<name>, in family stock, and nothing else is")
        hits.extend(family_hits(name, fam, deps, features))
        for section, dep, _ in deps:
            if dep in DEV_ONLY and section != "dev-dependencies":
                hits.append(f"{name}: {dep} is test-only; name it under [dev-dependencies]")
                continue
            if dep in DEV_ONLY or not (dep.startswith("oss-") or dep == "chunkjson"):
                continue
            if dep not in LAYERS:
                hits.append(f"{name}: depends on {dep}, which has no layer")
            elif LAYERS[dep][0] >= layer:
                hits.append(f"{name} (layer {layer}) depends on {dep} (layer {LAYERS[dep][0]}) in [{section}]: "
                            "dependencies point downward only")
    for crate in STANDALONE:
        root = (ROOT / crate).resolve()
        for manifest in sorted((ROOT / crate).rglob("Cargo.toml")):
            if "target" in manifest.relative_to(ROOT).parts:
                continue
            rel = manifest.relative_to(ROOT).as_posix()
            _, deps, _ = read_manifest(manifest.read_text(encoding="utf-8"))
            for section, dep, body in deps:
                path = PATH_DEP.search(body)
                outside = path and not (manifest.parent / path.group(1)).resolve().is_relative_to(root)
                if dep.startswith("oss-") or outside:
                    hits.append(f"{rel}: {crate} is standalone; it may not depend on workspace crates or paths outside it ({dep})")
    return report("check-layering", hits)


if __name__ == "__main__":
    sys.exit(main())
