# Nodes info: os, process and plugins

## Serves

Compat row S-13 (`_nodes` info sections `os`, `process` and `plugins` missing). After [stock-discovery](../stock-discovery/SPEC.md). Scalability: the sections are of the answering node only and read from its own process, so the answer grows with the live nodes by the lease fields it already drew.

## Change

`GET /_nodes[/{node_id}][/{metric}]` and `GET /_nodes/{node_id}/info/{metric}` also draw, for the answering node:

- `os`: `refresh_interval_in_millis` 1000, `name` (`Linux`), `arch` (`amd64` for x86_64), `version` (the kernel release), `available_processors` and `allocated_processors` (the process's parallelism).
- `process`: `refresh_interval_in_millis` 1000, `id` (the pid), `mlockall` false.
- `plugins`: one entry for each built-in plugin the node serves now, as `GET /_cat/plugins` lists them: `name`, `version` (the distribution's, with a fourth part), `opensearch_version`, `description`, `extended_plugins` `[]`, `has_native_controller` false, `licensed` false, `type` `isolated`.

A section is drawn when the request names no metric or names it (`/_nodes/os,plugins`). No store request is made.

Not here: the `jvm`, `thread_pool`, `settings`, `modules`, `ingest`, `aggregations` and `search_pipelines` sections (no JVM; the others have no source worth drawing), these three sections for a peer (a lease carries no host facts and a node never asks a peer), and stock's `java_version`, `classname` and `pretty_name` fields.

## Acceptance criteria

- AC-1: the answering node's entry has `os` with at least one processor, equal available and allocated counts, and the refresh interval.
- AC-2: its entry has `process.id` equal to the pid and `mlockall` false.
- AC-3: a peer's entry has none of the three sections.
- AC-4: a metric path draws only the sections it names.
- AC-5: on an assembled node `plugins` names the same built-ins as `GET /_cat/plugins`, as many, each named `opensearch-*`.

## Test plan

AC-1 to AC-4: `crates/node/tests/nodes_routes/info_sections.rs` and a unit test in `src/nodes_info.rs`. AC-5: the assembled-node test in `tests/server/cluster_assemble.rs`.

## S3 request budget

Unchanged: no store request; the tests assert it for AC-1 to AC-4.

## Switch

None: a read-only addition to an answer, from the process itself.

## Risks

A client that reads `jvm` still finds none. The processor count is the process's parallelism, which a container limit lowers, as stock's is.
