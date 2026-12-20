# Node settings file

## Serves

[ADR 0217](../../adr/0217-node-settings-read-like-stock-opensearch.md), [ADR 0191](../../adr/0191-operational-settings-are-persisted-not-env.md): the node-local boot values (store, node id, ports, memory sizing, membership) are node settings read the way stock OpenSearch reads `opensearch.yml`, not bare environment variables.

## Change

A node builds its boot lookup from four layers, highest first, mirroring stock `InternalSettingsPreparer` and the Docker entrypoint:

1. `-E key=value` / `-Ekey=value` on the command line, and each environment variable named like a setting (`^[a-z0-9_]+\.[a-z0-9_]+`, non-empty), which the stock Docker entrypoint turns into `-E`.
2. `opensearch.yml` in `$OPENSEARCH_PATH_CONF` (default `./config`): nested YAML or flat dotted keys, lists joined with commas; a missing file is fine.
3. The legacy `OSS_*` variable, lowest, deprecated: it still works and is named in a warning with the setting that replaces it.
4. The built-in default.

`${VAR}` and `${VAR:default}` are replaced in every value of layers 1 and 2 from the process environment; an unresolved name without a default refuses the start. A `force.` prefix on a key sets the key under it, over the rest, as in stock.

Names: an explicit table, `names.tsv`, one row per node-local boot value (the moved cluster knobs have none): `cluster.name` and `node.name` are stock's, `serverless.membership.k8s.x` is `OSS_MEMBERSHIP_K8S_X`, any other row is `serverless.node.x`. `network.host`, `http.host`, `http.port`, `transport.host` and `transport.port` fill the HTTP and transport addresses; setting one together with the row's own address key is refused. A key in the settings registry (a cluster or index setting), and an `index.serverless.*` key, is refused with a pointer to the settings API; an unknown `serverless.*` key is refused as stock refuses an unknown setting; a key outside `serverless.` is warned about and ignored; a key set but never read is reported once the node is configured. The file is capped at 1 MiB, nests at most 32 levels, and may hold no anchor, alias or second document. No error or warning holds a value.

Not changed: persisted cluster and index settings; the three direct `std::env::var` reads outside the boot lookup stay (`OSS_SECURITY_COMPLIANCE_SALT`, `OSS_GEOSPATIAL_HOSTS`, `OSS_EXTENSIONS_PERCENT`).

## Acceptance criteria

- AC-1: a value in `opensearch.yml` reaches the boot lookup under its `OSS_*` name, whether the YAML is nested (`serverless: {node: {fs_root: x}}`) or flat (`serverless.node.fs_root: x`); a list becomes a comma-joined value.
- AC-2: `-E` beats `opensearch.yml`, which beats the legacy variable; each lower layer answers when the higher ones do not set the key.
- AC-3: `-E` with an empty value, with no `=`, or naming one key twice is refused, as stock refuses it; `-E key=value` as two arguments is read like `-Ekey=value`.
- AC-4: a lowercase dotted environment variable with a value acts as `-E`; naming the same key in `-E` too is refused; an empty one is ignored.
- AC-5: `${VAR}` and `${VAR:default}` resolve in file and `-E` values, nest in a default, and an unresolved `${VAR}` is refused naming the variable.
- AC-6: `force.<key>` overrides `<key>`.
- AC-7: a legacy `OSS_*` variable that answers a boot value produces a deprecation warning naming the replacing setting; one that a higher layer overrides says it is ignored.
- AC-8: `cluster.name`, `node.name`, `http.host`/`http.port` and `transport.host`/`transport.port` give the node's cluster, id and listen addresses; a port range uses its first port; an explicit `serverless.node.http_addr` wins over them.
- AC-9: the Kubernetes provider's values read through `serverless.membership.k8s.*`.
- AC-10: a registered cluster or index setting, and an unknown `serverless.*` key, are refused without echoing the value; a key outside `serverless.` is warned about; a key set and never read is reported.
- AC-11: a duplicate key in the YAML (after flattening), a non-scalar mixed with a nested key, and invalid YAML are refused naming the file.
- AC-12: `node_config` over this lookup builds a node from a file and `-E` alone, and the binary reads its arguments, environment and file through it (`oss_node::boot::persisted::node_settings`).
- AC-13: the name table is well formed, every name is read in the code and none is a moved knob (`scripts/check-node-settings.py`, with planted violations in `scripts/selftest-checks.py`).
- AC-14: a file over 1 MiB, nested deeper than 32 levels, or holding an anchor, alias or second document is refused.

## Test plan

Unit tests per module (yaml, substitution, args, layers, names) written first and seen red against stubs; `AC-12` by a test that runs `node_config` over a lookup built from a file and arguments.

## S3 request budget

Unchanged: the file is read once at start from local disk; no store request.

## Switch

None: with no file and no `-E`, the lookup is the legacy variable lookup unchanged, so there is no downside to switch off.

- AC-15: the state role's `serverless.state.*` keys (registered, not dynamic) are node-local boot values read under their own key (no `OSS_*` name, no table row): `opensearch.yml` and `-E` set them, the cluster register does not, and the same keys are no longer refused as cluster settings in the file.
- AC-16: stock's `node.attr.<attribute>` in `opensearch.yml`, `-E` or a dotted environment variable sets the node attribute the zone lookup reads (`OSS_NODE_ATTR_<ATTRIBUTE>`, upper case, anything but a letter or digit an underscore), with no table row and no unread-setting report; the legacy `OSS_NODE_ATTR_<ATTRIBUTE>` variable still answers below them, named as deprecated, or as ignored where a `node.attr.` key sets the same attribute.

## Risks

A key in the table that is read lazily cannot be known unread at start, so an unread key is reported, not refused. A YAML dependency (`saphyr`, pure safe Rust, MIT OR Apache-2.0) joins the node's build. The Kubernetes provider's `label_selector` row is added where that value is read (`feature/ebs-mode`); the table holds only names the code on `main` reads.
