#!/usr/bin/env python3
"""Keeps stock shards off Rust nodes in a stock OpenSearch cluster (ADR 0218
decision D6, docs/specs/stock-placement). Run once, before a Rust node with
`serverless.node.stock_storage` joins; `--remove` undoes it (M4).

  install.py --url http://java-node:9200 [--user name:password] [--remove] [--dry-run]

It does two things through the REST API, nothing else:

- appends `shard_indexing_pressure_enabled` to the persistent
  `cluster.routing.allocation.awareness.attributes` (and to the transient
  one, when set), keeping the entries already there. Every Java node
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
    def __init__(self, url, user, insecure):
        self.url = url.rstrip("/")
        self.headers = {"Content-Type": "application/json"}
        if user:
            self.headers["Authorization"] = "Basic " + base64.b64encode(user.encode()).decode()
        self.context = ssl._create_unverified_context() if insecure else None

    def call(self, method, path, body=None):
        data = json.dumps(body).encode() if body is not None else None
        req = urllib.request.Request(self.url + path, data=data, method=method, headers=self.headers)
        try:
            with urllib.request.urlopen(req, timeout=60, context=self.context) as resp:
                return json.loads(resp.read())
        except urllib.error.HTTPError as e:
            sys.exit(f"install: {method} {path}: {e.code} {e.read().decode(errors='replace')}")


def listed(value):
    """The entries of a list setting, given as a list or a comma string."""
    if value is None:
        return None
    items = value if isinstance(value, list) else str(value).split(",")
    return [i.strip() for i in items if i.strip()]


def awareness_changes(settings, remove):
    """The cluster settings body that adds or removes the sentinel."""
    body = {}
    for layer in ("persistent", "transient"):
        current = listed(settings.get(layer, {}).get(AWARENESS))
        if current is None and (layer == "transient" or remove):
            continue
        current = current or []
        if remove:
            after = [a for a in current if a != SENTINEL]
        else:
            after = current if SENTINEL in current else current + [SENTINEL]
        if after != current:
            body[layer] = {AWARENESS: ",".join(after) if after else None}
    return body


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
    parser.add_argument("--insecure", action="store_true", help="do not verify the node's TLS certificate")
    parser.add_argument("--remove", action="store_true", help="undo the install (M4)")
    parser.add_argument("--dry-run", action="store_true", help="print the changes, make none")
    args = parser.parse_args()
    api = Api(args.url, args.user, args.insecure)

    wanted = ",".join(EXCLUDES + REQUIRES + ["index.auto_expand_replicas"])
    indices = api.call("GET", f"/_all/_settings/{wanted}?expand_wildcards=all&flat_settings=true")
    for name, body in index_changes(indices, args.remove):
        print(f"install: index [{name}]: {json.dumps(body)}")
        if not args.dry_run:
            api.call("PUT", f"/{urllib.parse.quote(name)}/_settings?expand_wildcards=all", body)

    settings = api.call("GET", "/_cluster/settings?flat_settings=true")
    body = awareness_changes(settings, args.remove)
    if body:
        print(f"install: cluster settings: {json.dumps(body)}")
        if not args.dry_run:
            api.call("PUT", "/_cluster/settings", body)
    print("install: done" + (" (dry run)" if args.dry_run else ""))


if __name__ == "__main__":
    main()
