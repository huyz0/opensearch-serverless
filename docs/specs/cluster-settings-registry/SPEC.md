# A cluster settings update is checked against the settings registry

## Serves

OpenSearch compatibility and [settings-registry](../settings-registry/SPEC.md), which promised that a cluster update is checked with `Registry::check_update`. Nothing called it: `PUT /_cluster/settings` stored a bad value of a registered setting, every node then skipped it as unparseable, and the caller got 200.

## Change

- `ClusterService::with_registry` gives the route the node's registry (`admin_assemble` passes `settings::registry()`, and a malformed registry refuses to assemble with `AssembleError::Settings`).
- A value a registered setting refuses (a bound, a choice, a number that does not parse) is 400 `illegal_argument_exception` in the registry's words, and nothing is written. An `index.serverless.` key is refused as unknown, as the Java's validator does. A removal (`null`) is never refused.
- Whether a setting may change while a node runs is not judged: the register is shared with Java nodes, which read keys this node reads once at boot, and most `dynamic` flags here do not say yet what a node follows.
- A key no registered setting, coordinator check (`serverless.bucket`, `segment_placement`, `tail_overlay`, `refresh_visibility`, `replication.enabled`, the checkpoint age) or replication remote store reads is stored, as before, and named in a `Warning: 299` header, so a typo or a stock plugin key this node does not read is no longer silent. Refusing them would refuse the Java shell's own keys, which this registry does not all define.
- A node follows the Java shell's cluster key for refresh visibility, `serverless.refresh_visibility`, before the node key `serverless.search.refresh_visibility` in the register; before, a PUT of the shell's key (the one the coordinator checks) changed no Rust node.

## Acceptance criteria

- AC-1: a PUT setting `serverless.sql.size_limit` to `lots` or `0`, `serverless.search.refresh_visibility` to `nowhere`, or any `index.serverless.` key is 400 `illegal_argument_exception` naming the key, and the register stays empty.
- AC-2: a good value of a registered setting and a removal of one answer 200 with no `Warning` header.
- AC-3: a key nothing reads (`serverless.typo`, `plugins.alerting.enabled`) is stored and answered with a `Warning` of the `299 - "..."` form naming each key.
- AC-4: the refresh visibility in force is the register's `serverless.refresh_visibility` when it names a mode, else its `serverless.search.refresh_visibility`, else the node's.
- AC-5: a `transient` section is stored as persistent settings (alone or beside `persistent`), validated like them, and the answer carries a `Warning: 299` saying so; a key in both sections is 400; GET lists the key under `persistent` and `transient` stays `{}`.

## Test plan

AC-1 to AC-3: `crates/node/tests/it/cluster_routes.rs`, whose rig now carries the registry; AC-1 and AC-3 failed with the check unplugged (200, no header). AC-4: `cluster_live` unit test, failed before (the shell key was ignored).

## S3 request budget

Unchanged: the check runs before the register's one GET and one PUT, on what the body names.

## Switch

None: stock refuses an invalid value, and a warning changes no body.

## Risks

- A setting this node registers with a bound tighter than the Java's would refuse a value a Java node takes; the registry ports the Java's bounds, so this would be a porting bug, visible as a 400.
- The warning names keys a plugin loaded at run time might read; no plugin tier declares settings yet.
