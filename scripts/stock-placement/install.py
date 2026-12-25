#!/usr/bin/env python3
"""Keeps stock shards off Rust nodes in a stock OpenSearch cluster (ADR 0218
decision D6, docs/specs/stock-placement). Run once, before a Rust node with
`serverless.node.stock_storage` joins; `--remove` undoes it once Rust nodes
can hold stock shards, and refuses while a Rust data node is in the cluster.

  install.py --url https://java-node:9200 [--user name:password]
             [--cert admin.pem --key admin-key.pem] [--cacert root-ca.pem]
             [--remove] [--dry-run]

With the security plugin, the security config index is a protected system
index: only the admin certificate (`--cert`, `--key`) may change its settings.
An index with a write block on its metadata (`index.blocks.read_only`,
`read_only_allow_delete`, `metadata`) is named and nothing is changed.

It does two things through the REST API, nothing else:

- appends `shard_indexing_pressure_enabled` to the persistent
  `cluster.routing.allocation.awareness.attributes` (and to the transient
  one, when set), keeping the entries already there, those of
  `opensearch.yml` included. Every Java node
  carries that attribute and a Rust node never does, so the manager's
  awareness decider places no shard of a stock index on a Rust node;
- sets `index.routing.allocation.exclude.oss_storage_hybrid` and `_ebs` to
  `true` on every index set to `auto_expand_replicas: *-all` that is not
  marked `index.routing.allocation.require.oss_storage_*`, as awareness
  ignores such indices (the security plugin's config index is one).

Running it twice changes nothing more. A Rust data node refuses to join a
cluster where either is missing, and names this command.
"""
import argparse
import base64
import json
import ssl
import sys
import urllib.error
import urllib.parse
import urllib.request

SENTINEL = "shard_indexing_pressure_enabled"
AWARENESS = "cluster.routing.allocation.awareness.attributes"
MODES = ("hybrid", "ebs")
EXCLUDES = [f"index.routing.allocation.exclude.oss_storage_{m}" for m in MODES]
REQUIRES = [f"index.routing.allocation.require.oss_storage_{m}" for m in MODES]


class Api:
    def __init__(self, args):
        self.url = args.url.rstrip("/")
        self.headers = {"Content-Type": "application/json"}
        if args.user:
            self.headers["Authorization"] = "Basic " + base64.b64encode(args.user.encode()).decode()
        self.context = None
        if self.url.startswith("https:"):
            if args.insecure:
                self.context = ssl._create_unverified_context()
            else:
                self.context = ssl.create_default_context(cafile=args.cacert)
            if args.cert:
                self.context.load_cert_chain(args.cert, args.key)

    def call(self, method, path, body=None):
        data = json.dumps(body).encode() if body is not None else None
        req = urllib.request.Request(self.url + path, data=data, method=method, headers=self.headers)
        try:
            with urllib.request.urlopen(req, timeout=60, context=self.context) as resp:
                return json.loads(resp.read())
        except urllib.error.HTTPError as e:
            sys.exit(f"install: {method} {path}: {e.code} {e.read().decode(errors='replace')}")
        except (urllib.error.URLError, OSError) as e:
            sys.exit(f"install: {method} {self.url}{path}: {e}")


def listed(value):
    """The entries of a list setting, given as a list or a comma string."""
    if value is None:
        return None
    items = value if isinstance(value, list) else str(value).split(",")
    return [i.strip() for i in items if i.strip()]


def awareness_changes(settings, remove):
    """The cluster settings body that adds or removes the sentinel. The
    persistent list starts from the effective one: the node's own
    (`opensearch.yml`, under `defaults`) when none is persistent."""
    body = {}
    for layer in ("persistent", "transient"):
        current = listed(settings.get(layer, {}).get(AWARENESS))
        if current is None and (layer == "transient" or remove):
            continue
        if current is None:
            current = listed(settings.get("defaults", {}).get(AWARENESS)) or []
        if remove:
            after = [a for a in current if a != SENTINEL]
        else:
            after = current if SENTINEL in current else current + [SENTINEL]
        if after != current:
            body[layer] = {AWARENESS: ",".join(after) if after else None}
    return body


BLOCKS = ("index.blocks.read_only", "index.blocks.read_only_allow_delete", "index.blocks.metadata")


def blocked(indices, names):
    """The indices among `names` whose metadata a write block refuses."""
    return [n for n in names if any(str(indices[n].get("settings", {}).get(b, "")).strip() == "true" for b in BLOCKS)]


def index_changes(indices, remove):
    """(index, settings body) for each index whose excludes change."""
    out = []
    for name, entry in sorted(indices.items()):
        settings = entry.get("settings", {})
        to_all = str(settings.get("index.auto_expand_replicas", "")).strip().endswith("-all")
        marked = any(str(settings.get(k, "")).strip() == "true" for k in REQUIRES)
        has = [str(settings.get(k, "")).strip() == "true" for k in EXCLUDES]
        if remove:
            if any(has) and not marked:
                out.append((name, {k: None for k in EXCLUDES}))
        elif to_all and not marked and not all(has):
            out.append((name, {k: "true" for k in EXCLUDES}))
    return out


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--url", required=True, help="a node's HTTP address, as http://host:9200")
    parser.add_argument("--user", help="name:password for basic authentication")
    parser.add_argument("--cert", help="client certificate (PEM), the admin's for the security config index")
    parser.add_argument("--key", help="the client certificate's key (PEM)")
    parser.add_argument("--cacert", help="CA bundle (PEM) to verify the node's TLS certificate")
    parser.add_argument("--insecure", action="store_true", help="do not verify the node's TLS certificate")
    parser.add_argument("--remove", action="store_true", help="undo the install, once Rust nodes hold stock shards")
    parser.add_argument("--dry-run", action="store_true", help="print the changes, make none")
    args = parser.parse_args()
    api = Api(args)

    if args.remove:
        rust = [r for r in api.call("GET", "/_cat/nodeattrs?format=json&h=node,attr")
                if r["attr"].startswith("oss_storage_")]
        if rust:
            sys.exit(f"install: --remove refused: Rust data nodes are in the cluster ({sorted({r['node'] for r in rust})}); "
                     "stock shards would be placed on them")
    wanted = ",".join(EXCLUDES + REQUIRES + list(BLOCKS) + ["index.auto_expand_replicas"])
    indices = api.call("GET", f"/_all/_settings/{wanted}?expand_wildcards=all&flat_settings=true")
    plugins = {r["component"] for r in api.call("GET", "/_cat/plugins?format=json&h=component")}
    if "opensearch-security" in plugins and ".opendistro_security" not in indices:
        sys.exit("install: the security plugin is installed but its config index [.opendistro_security] is not "
                 "visible to these credentials; run with the admin certificate (--cert, --key)")
    changes = index_changes(indices, args.remove)
    refused = blocked(indices, [n for n, _ in changes])
    if refused:
        sys.exit(f"install: indices with a metadata write block, changed nothing: {refused}; "
                 f"lift the block, run again, and set it back")
    for name, body in changes:
        print(f"install: index [{name}]: {json.dumps(body)}")
        if not args.dry_run:
            api.call("PUT", f"/{urllib.parse.quote(name)}/_settings?expand_wildcards=all", body)

    settings = api.call("GET", "/_cluster/settings?flat_settings=true&include_defaults=true")
    body = awareness_changes(settings, args.remove)
    if body:
        print(f"install: cluster settings: {json.dumps(body)}")
        if not args.dry_run:
            api.call("PUT", "/_cluster/settings", body)
    print("install: done" + (" (dry run)" if args.dry_run else ""))


if __name__ == "__main__":
    main()
