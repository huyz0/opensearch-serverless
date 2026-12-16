# Fork a sealed deployment or one index

For sources with a live catalog, use [live branches](live-branches.md).

Use a binary built with reader, writer and coordinator. Use the same
storage configuration for the management commands and the serving nodes.
Reserve `branch-store-v1/` exclusively for branches. The source must use a
nonempty deployment prefix ending in a slash. An empty base or another
branch cannot serve as a source.

## Prepare the cut

Stop ingestion and metadata updates, complete recovery and publish every
acknowledged write. Drain **all** source nodes, including janitors and
other background services. Check that the retirement reports show zero
busy, failed and unfinished shards. Resolve outstanding publication failures
before continuing. Prevent old processes from restarting or writing to the
source. This requires a maintenance window even for a single index.

The seal records the operator's assertion. It cannot detect a running
writer or repair incomplete publication. Keep the source read-only after
sealing. Exclude it from expiration and independent cleanup.

## Create and serve

This PowerShell example assumes an existing drained deployment with
`OSS_BASE=production/` and the usual store variables already set.

```powershell
oss-node branch seal production/ --drained
oss-node branch create primary --sealed-base production/
oss-node branch create staging --sealed-base production/
oss-node branch create dev --sealed-base production/ --index logs
```

Check each command succeeds before continuing. Route production traffic
to a new fleet mounted on `primary`. Give every deployment separate
discovery, endpoints and node identities. For example, start a dev node
in a separate process with its own addresses and cache directories.

```powershell
$env:OSS_BASE = ""
$env:OSS_BRANCH = "dev"
$env:OSS_NODE_ID = "dev-1"
oss-node
```

Use ordinary document and search requests against the dev endpoint.
The inherited index is still called `logs`. New indices and changes stay
local. A single-index fork accepts a standalone concrete index. It excludes
aliases, bucket members and other source descriptors. A cluster fork
inherits the index catalog, bucket manifests, templates and cluster settings.
Configure access controls and runtime services separately before admitting
traffic. A single-index mount shares underlying storage and packed bytes
and provides no tenant isolation boundary.

## Retire and reclaim

Drain the child's entire fleet and prevent restarts first. Drop disables
future mounts and reserves the name. Purge is irreversible, runs in bounded
batches and can be repeated after interruption.

```powershell
oss-node branch drop dev
oss-node branch purge dev
```

Retain the source until every dependent deployment is retired. There is
no automated base reclamation. An active mount cannot detect a drop.

## Storage requests

| Operation | Successful path |
| --- | --- |
| Seal once | One live marker HEAD and one conditional PUT |
| Create cluster | One seal HEAD and one conditional PUT |
| Create single index | Same plus one descriptor GET |
| Mount | One root GET and one single-entry source pack prefix LIST when packing is enabled |
| Start direct node with a nonempty base | Two marker HEADs per store mount |
| Cold inherited key | Local miss followed by source lookup |
| Published local writes | Ordinary segment or WAL PUT and existing manifest CAS |
| Drop | One root GET and one CAS |
| Purge | One LIST and up to one batch delete per 64 child keys |

Bootstrap can mount twice, for settings and serving. Cold creation and
conflicts can require additional register reads. A wildcard listing still
visits the matching descriptors. No background process scans the catalog
to maintain a branch. See [ADR 0215](../adr/0215-writable-branches-over-sealed-prefixes.md).
