# Live plugin switches

## Serves

Settings are persisted and dynamic, as stock's plugin switches are: turning a plugin off or on in the cluster register takes effect on running nodes, with no restart. Follows [persisted-switches](../persisted-switches/SPEC.md).

## Change

- `oss_rest::Router::gated` gates the routes registered after it on an `AtomicBool`: while it reads false they are absent from resolution, so a request is answered exactly as a path nothing serves (400 `no handler found`, or a 405 naming only the methods still served).
- `oss_node::plugin_gates::PluginGates` holds the flags of SQL, PPL, ML, async search, observability and reports, replacing their `assemble::Config` booleans. Their routes are always mounted and gated; SQL and PPL keep the stock `SQLFeatureDisabledException` answer, read from the flag on each request.
- The cluster settings thread (`boot::follow`) runs on every node, not only with the tail overlay on, and each read that finds a newer register applies it to the flags. The node that takes an update applies it at once through the change hint.

Not changed: ISM, AD, alerting, notifications, LTR, k-NN, nested, gRPC and native plugins are still read at start (their loops and mapping checks are the next change). The defaults.

## Acceptance criteria

- AC-1: a route gated on a flag that reads false is not found, for its method and for others, prefix routes included; a route registered before the gate or after `gated(None)` is unaffected; setting the flag serves it again.
- AC-2: on a running node, `serverless.reports.enabled: false` and `serverless.sql.enabled: false` turn the reports paths into an unknown route and SQL into its disabled answer; removing the first and setting the second true serves them again.
- AC-3: a peer that did not take the update follows it at its next poll, and the node that took it applies it without waiting for its own poll.
- AC-4: the register sets each flag: its value, or its default when unset; a value the setting refuses leaves the flag as it was.

## Test plan

AC-1 `crates/rest/src/router_tests.rs::a_gated_route_is_absent_while_its_gate_is_off`, seen red with every route live. AC-2 and AC-3 `crates/node/tests/server/boot_plugin_switches.rs`, seen red with the flags never applied. AC-4 `crates/node/src/plugin_gates.rs` tests.

## S3 request budget

One GET of the cluster register a node a poll (30 s) and one a change hint, on every node: `cluster_settings.read.requests`. Before, only nodes with the tail overlay on made it, and with the overlay on by default most did. Nothing per index or per request: a request reads one atomic flag.

## Switch

None: following the register is the compatible behaviour, and a flag check costs one relaxed atomic load.

## Risks

A plugin off is still built: its services exist and hold what they did (no thread, no request), so turning it on needs nothing more. A request in flight when a plugin turns off finishes.
