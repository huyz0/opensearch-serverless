"""What switch.py decides without asking the cluster: which sources it
refuses, the target's create or restore body, the alias flip and the
sample comparison (docs/specs/stock-switch). Tested offline by
selftest.py."""
import fnmatch
import json

META = "serverless_switch"
MARKER = "index.routing.allocation.require.oss_storage_hybrid"
EBS_MARKER = "index.routing.allocation.require.oss_storage_ebs"
# The marker of each storage mode a target may take.
MARKERS = {"hybrid": MARKER, "ebs": EBS_MARKER}
REINDEX = "indices:data/write/reindex"
# Settings the target takes from the source, as flat keys or key prefixes.
COPIED = ("index.analysis.", "index.refresh_interval", "index.max_result_window",
          "index.max_inner_result_window", "index.max_ngram_diff", "index.max_shingle_diff",
          "index.mapping.", "index.query.default_field", "index.max_terms_count",
          "index.max_regex_length", "index.max_docvalue_fields_search",
          "index.max_script_fields", "index.highlight.max_analyzed_offset")
# Settings set on the target only after the copy, so the copy does not run them again.
AFTER_COPY = ("index.default_pipeline", "index.final_pipeline")
# Settings that describe the source copy, not its data: not copied, not reported.
OWN = ("index.creation_date", "index.uuid", "index.version.", "index.provided_name",
       "index.number_of_shards", "index.number_of_replicas", "index.auto_expand_replicas",
       "index.routing.allocation.", "index.blocks.write", "index.replication.type",
       "index.number_of_routing_shards", "index.unassigned.node_left.delayed_timeout",
       "index.history.uuid", "index.resize.", "index.shrink.", "index.split.")
# Source settings a restore into the target leaves out: a write block the
# switch set, and allocation filters that would keep it off the members.
RESTORE_IGNORED = ("index.blocks.", "index.routing.allocation.", "index.replication.type")
# The settings that make a restored index a hybrid one on the members.
HYBRID = {MARKER: "true", "index.auto_expand_replicas": "0-all",
          "index.unassigned.node_left.delayed_timeout": "0"}
# The zone rule an ebs index's copies follow on the members, as
# crates/node/src/stock/data_plane/zones.rs states it (selftest.py mirrors
# its zones_tests.rs cases): Rust nodes serving ebs in this many zones.
EBS_ZONES = 3
# The attribute every Java node carries and no Rust node does.
SENTINEL = "shard_indexing_pressure_enabled"
AWARENESS = "cluster.routing.allocation.awareness.attributes"


def marked(storage):
    """The settings that make a target a `storage` index on the members."""
    return {MARKERS[storage]: "true", "index.auto_expand_replicas": "0-all",
            "index.unassigned.node_left.delayed_timeout": "0"}


def listed(value):
    """A list setting's items, as `_cluster/settings?flat_settings=true`
    gives it (a comma-joined string or a JSON list), blanks dropped; None
    when unset."""
    if value is None:
        return None
    items = value if isinstance(value, list) else str(value).split(",")
    return [str(t).strip() for t in items if str(t).strip()]


def zone_attribute(cluster_settings):
    """The node attribute naming a zone: the first awareness attribute
    (transient over persistent), the sentinel aside, else `zone`."""
    found = listed(cluster_settings.get("transient", {}).get(AWARENESS))
    if found is None:
        found = listed(cluster_settings.get("persistent", {}).get(AWARENESS)) or []
    return next((name for name in found if name != SENTINEL), "zone")


def by_node(attrs):
    """`_cat/nodeattrs` rows as {node: {attribute: value}}, a node keyed
    by its name and transport address (the `id` column is cut to four
    characters, and `full_id` is refused there)."""
    nodes = {}
    for row in attrs:
        key = (row["node"], row.get("ip"), row.get("port"))
        nodes.setdefault(key, {})[row["attr"]] = row.get("value") or ""
    return nodes


def ebs_zones(attrs, cluster_settings):
    """(the zone attribute, {zone: Rust nodes serving ebs there}, nodes
    serving ebs with no zone)."""
    attribute = zone_attribute(cluster_settings)
    zones, unzoned = {}, 0
    for node in by_node(attrs).values():
        if node.get("oss_storage_ebs") != "true" or SENTINEL in node:
            continue
        zone = (node.get(attribute) or "").strip()
        if zone:
            zones[zone] = zones.get(zone, 0) + 1
        else:
            unzoned += 1
    return attribute, zones, unzoned


def ebs_refusals(attrs, cluster_settings):
    """Why no ebs copy would open on the members, as the members judge it:
    too few zones (zone_shortfall), or awareness naming another attribute
    than `zone` (attribute_refusal)."""
    why = []
    attribute, zones, unzoned = ebs_zones(attrs, cluster_settings)
    if len(zones) < EBS_ZONES:
        none = f", {unzoned} with no zone" if unzoned else ""
        why.append(f"an ebs index needs Rust nodes serving ebs in at least {EBS_ZONES} zones"
                   f" (node attribute [{attribute}], set by [serverless.node.attributes] as {attribute}:<zone>);"
                   f" found {len(zones)} [{', '.join(sorted(zones))}]{none}")
    if attribute != "zone":
        why.append("an ebs index's copies span the zones Rust members name in node attribute [zone],"
                   f" but the cluster's awareness names [{attribute}]")
    return why


def ebs_fragile(attrs, cluster_settings):
    """A warning when losing one zone would leave fewer than two members
    in every other zone, so writes stop until it returns; None otherwise."""
    _, zones, _ = ebs_zones(attrs, cluster_settings)
    if len(zones) >= EBS_ZONES and not any(n >= 2 for n in zones.values()):
        return (f"every zone holds one member serving ebs ({', '.join(sorted(zones))}): once the writer's zone is"
                " lost, writes stop until it returns (two members in some zone keep them going, degraded)")
    return None


# Settings whose meaning the target would lose: the source is refused.
REFUSED = {
    "index.sort.": "an index sort (the hybrid writer does not sort segments)",
    "index.similarity.": "a custom similarity",
    "index.plugins.index_state_management.": "an ISM policy (move it after the switch)",
    "index.opendistro.index_state_management.": "an ISM policy (move it after the switch)",
    "index.plugins.replication.": "cross-cluster replication",
    "index.remote_store.": "a remote store index",
}


class Refused(Exception):
    pass


def starts(key, prefixes):
    return any(key == p or (p.endswith(".") and key.startswith(p)) for p in prefixes)


def dynamic_objects(mapping, path="", off=False):
    """The paths of mapping objects where a new field is added to the
    mapping; with `off`, those where it is kept unmapped (`dynamic: false`)."""
    found = []
    want = ("false",) if off else ("true", "runtime")
    if str(mapping.get("dynamic", "true" if not path else "inherit")).lower() in want:
        found.append(path or "<root>")
    for name, field in (mapping.get("properties") or {}).items():
        if "properties" in field or field.get("type") in (None, "object", "nested"):
            found += dynamic_objects(field, f"{path}.{name}" if path else name, off)
    return found


def refusals(name, src, state, plugins, members, dynamic, storage="hybrid"):
    """Why `name` cannot be moved, in the order found; empty when it can.
    `src` is `GET /<name>?flat_settings=true`'s entry, `state` its cluster
    state metadata entry, `plugins` every node's plugin names, `members`
    the nodes announcing `oss_storage_<storage>`."""
    why = []
    settings, mapping = src.get("settings", {}), src.get("mappings", {})
    if state.get("state") != "open":
        why.append("the index is closed")
    if name.startswith(".ds-"):
        why.append("a data stream backing index (move the data stream instead)")
    if str(settings.get("index.hidden", "false")).lower() == "true" or name.startswith("."):
        why.append("a hidden or system index")
    if any(settings.get(m) for m in MARKERS.values()):
        why.append("already a serverless index")
    source = mapping.get("_source", {})
    if str(source.get("enabled", "true")).lower() == "false":
        why.append("_source is disabled, so there is nothing to copy from")
    if source.get("includes") or source.get("excludes"):
        why.append("_source keeps only some fields, so a copy would lose the others")
    if dynamic is None and dynamic_objects(mapping):
        why.append("dynamic mapping at " + ", ".join(dynamic_objects(mapping))
                   + f" (new fields are not added to a {storage} mapping yet: pass --dynamic strict or false)")
    for block in ("read", "metadata", "read_only", "read_only_allow_delete"):
        if str(settings.get(f"index.blocks.{block}", "false")).lower() == "true":
            why.append(f"index.blocks.{block} (the copy needs to read the source and set its write block)")
    if int(settings.get("index.routing_partition_size", "1")) > 1:
        why.append("index.routing_partition_size above 1")
    for key in sorted(settings):
        for prefix, what in REFUSED.items():
            if key.startswith(prefix) and what not in why:
                why.append(what)
        if key.startswith("index.analysis.") and key.endswith("_path"):
            why.append(f"{key}: an analysis file on the Java nodes' disk")
    if "opensearch-security" in plugins:
        why.append("the security plugin is installed (not supported by this tool yet)")
    if not members:
        why.append(f"no node announces oss_storage_{storage} (start a member with serverless.node.stock_storage)")
    return why


def plan_refusals(src, dynamic, replace_source, snapshot_repo, stop_before_flip, via="reindex", warm=False,
                  storage="hybrid"):
    """Why the run as asked cannot be done: refusals of the options, not of the index."""
    why = []
    if storage == "ebs" and (via == "snapshot" or warm):
        why.append("a snapshot restores only into a hybrid index: --storage ebs copies with --via reindex"
                   " (no --warm, --delta or catch-up snapshots)")
    if via == "snapshot" and not snapshot_repo:
        why.append("--via snapshot restores from a snapshot: pass --snapshot-repo")
    if warm and via != "snapshot":
        why.append("--warm and --delta take a snapshot before the block: they need --via snapshot")
    if dynamic == "strict" and any(dynamic_objects(src.get("mappings", {}), off=True)):
        why.append("--dynamic strict with objects mapped dynamic: false (their unmapped fields would fail the copy:"
                   " pass --dynamic false)")
    if not src.get("aliases") and not replace_source and not stop_before_flip:
        why.append("no alias to move, so clients would stay on the blocked source (pass --replace-source)")
    if replace_source and not snapshot_repo:
        why.append("--replace-source deletes the source: pass --snapshot-repo so a snapshot of it is taken first")
    return why


def templates_matching(name, composable, legacy):
    """The index templates whose patterns match `name`: any would merge its
    settings, mappings or aliases into the target."""
    found = []
    for t in composable.get("index_templates", []):
        if any(fnmatch.fnmatchcase(name, p) for p in t["index_template"].get("index_patterns", [])):
            found.append(t["name"])
    for tname, t in sorted(legacy.items()):
        if any(fnmatch.fnmatchcase(name, p) for p in t.get("index_patterns", [])):
            found.append(tname)
    return found


def target_body(src, state, src_name, src_uuid, dynamic, blocked, storage="hybrid"):
    """(the target's create body, the source settings it drops)."""
    settings = src.get("settings", {})
    kept = {k: v for k, v in settings.items() if starts(k, COPIED)}
    dropped = sorted(k for k in settings if not starts(k, COPIED + OWN + AFTER_COPY))
    shards = int(settings["index.number_of_shards"])
    kept.update({
        "index.number_of_shards": shards,
        "index.number_of_routing_shards": int(state.get("routing_num_shards", shards)),
        **marked(storage),
    })
    mapping = json.loads(json.dumps(src.get("mappings", {})))
    if dynamic is not None:
        mapping["dynamic"] = dynamic
        strip_dynamic(mapping.get("properties") or {})
    meta = mapping.setdefault("_meta", {})
    meta[META] = record(src_name, src_uuid, blocked, storage)
    return {"settings": kept, "mappings": mapping}, dropped


def record(src_name, src_uuid, blocked, storage="hybrid"):
    """What the target's `_meta.serverless_switch` holds."""
    return {"from": src_name, "from_uuid": src_uuid, "source_was_blocked": blocked, "storage": storage}


def snapshot_name(src_name, src_uuid):
    """The snapshot a `--via snapshot` run restores from: one a source
    incarnation, so a resumed run finds it."""
    return f"switch-{src_name}-{src_uuid}".lower()


def warm_snapshot_name(src_name, src_uuid):
    """The snapshot `--warm` takes before the block, so the one taken
    under it copies only the files written since."""
    return f"{snapshot_name(src_name, src_uuid)}-warm"


def catch_up_snapshot_name(src_name, src_uuid, n):
    """The catch-up snapshots taken after the warm one and before the
    block: two names taken in turn, so the newest is kept while the next is
    taken and the one before it is dropped."""
    return f"{snapshot_name(src_name, src_uuid)}-catchup-{n % 2}"


def catch_up_done(seconds, previous, rounds, bound, max_rounds):
    """Why the catch-up snapshots stop after one that took `seconds` (the
    one before it `previous`, None for the first), `rounds` of them taken;
    None to take another. Stops once one is within `bound` (the snapshot
    under the block will copy about as much), when one was no faster than
    the one before (writes outrun the snapshots), or after `max_rounds`."""
    if seconds <= bound:
        return f"the last took {seconds:.1f} s, within {bound:g} s"
    if previous is not None and seconds >= previous:
        return f"the last took {seconds:.1f} s, no less than the {previous:.1f} s before it"
    if rounds >= max_rounds:
        return f"{rounds} taken, the most allowed"
    return None


def restore_body(src, src_name, target):
    """The `_restore` body making `target` from the snapshot of `src_name`."""
    settings = src.get("settings", {})
    return {
        "indices": src_name,
        "rename_pattern": "(.+)",
        "rename_replacement": target.replace("$", "\\$"),
        "include_aliases": False,
        "include_global_state": False,
        "index_settings": dict(HYBRID),
        # The snapshot is taken after the block, which `src` may predate.
        "ignore_index_settings": sorted({k for k in settings if starts(k, RESTORE_IGNORED) and k not in HYBRID}
                                        | {"index.blocks.write"}),
    }


def marked_mapping(src, src_name, src_uuid, dynamic, blocked):
    """The `_mapping` update recording a restored target as this tool's, with
    the `--dynamic` choice applied as the create body applies it."""
    mapping = src.get("mappings", {})
    meta = json.loads(json.dumps(mapping.get("_meta", {})))
    meta[META] = record(src_name, src_uuid, blocked)
    body = {"_meta": meta}
    if dynamic is not None:
        body["dynamic"] = dynamic
        properties = json.loads(json.dumps(mapping.get("properties") or {}))
        if set_dynamic(properties, dynamic):
            body["properties"] = properties
    return body


def set_dynamic(properties, value):
    """Sets `value` on every object mapped dynamic true or runtime: whether any was."""
    changed = False
    for field in properties.values():
        if str(field.get("dynamic", "")).lower() in ("true", "runtime"):
            field["dynamic"] = value
            changed = True
        changed |= set_dynamic(field.get("properties") or {}, value)
    return changed


def strip_dynamic(properties):
    for field in properties.values():
        if str(field.get("dynamic", "")).lower() in ("true", "runtime"):
            del field["dynamic"]
        strip_dynamic(field.get("properties") or {})


def alias_actions(src, target, aliases, replace_source):
    """One `_aliases` body moving every alias of `src` to `target`."""
    actions = []
    for alias, spec in sorted(aliases.items()):
        actions.append({"remove": {"index": src, "alias": alias}})
        add = {"index": target, "alias": alias}
        for key in ("filter", "index_routing", "search_routing", "is_write_index", "is_hidden"):
            if key in spec:
                add[key] = spec[key]
        actions.append({"add": add})
    if replace_source:
        actions.append({"remove_index": {"index": src}})
        actions.append({"add": {"index": target, "alias": src}})
    return {"actions": actions}


def differences(hits, docs):
    """Ids whose target copy is missing or differs from the source hit."""
    by_id = {d["_id"]: d for d in docs}
    bad = []
    for hit in hits:
        doc = by_id.get(hit["_id"])
        if not doc or not doc.get("found") or doc.get("_source") != hit.get("_source"):
            bad.append(hit["_id"])
    return bad
