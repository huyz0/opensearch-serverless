# Live plugin switches

## Serves

Settings are persisted and dynamic, as stock's plugin switches are: turning a plugin off or on in the cluster register takes effect on running nodes, with no restart. Follows [persisted-switches](../persisted-switches/SPEC.md).

## Change

- `oss_rest::Router::gated` gates the routes registered after it on an `AtomicBool`: while it reads false they are absent from resolution, so a request is answered exactly as a path nothing serves (400 `no handler found`, or a 405 naming only the methods still served).
- `oss_node::plugin_gates::PluginGates` holds the flags of SQL, PPL, ML, async search, observability, reports, ISM, AD, notifications, LTR, k-NN and nested, replacing their `assemble::Config` booleans. Their routes are always mounted and gated; SQL and PPL keep the stock `SQLFeatureDisabledException` answer, read from the flag on each request.
- ISM's create hook and runner, and AD's detector loop, check their flag on each create and tick: off, a tick reads nothing. A notification send while notifications are off is a failed delivery (403 `notifications are off`) that reads nothing. `sltr` finds the model resolver only while LTR is on (`oss_reader::ltr::models::install_gated`). A create accepts `knn_vector` and `nested` while their flags are on.
- The cluster settings thread (`boot::follow`) runs on every node, not only with the tail overlay on, and each read that finds a newer register applies it to the flags. The node that takes an update applies what it wrote to its flags at once, without the process-wide change hint, which a test process shares between nodes.

Not changed: ISM history, gRPC and native plugins are still read at start. The defaults.

## Acceptance criteria

- AC-1: a route gated on a flag that reads false is not found, for its method and for others, prefix routes included; a route registered before the gate or after `gated(None)` is unaffected; setting the flag serves it again.
- AC-2: on a running node, `serverless.reports.enabled: false` and `serverless.sql.enabled: false` turn the reports paths into an unknown route and SQL into its disabled answer; removing the first and setting the second true serves them again.
- AC-3: a peer that did not take the update follows it at its next poll, and the node that took it applies it without waiting for its own poll.
- AC-5: ISM, AD, LTR and k-NN routes turn absent and back, and a create refuses `nested` and `knn_vector` and accepts them again, as the register says, on a running node.
- AC-6: an assembled node's notifier sends nothing while notifications are off.
- AC-7: a built-in plugin's routes stay taken while its switch is off, so an external plugin claiming one is refused and the node starts; the plugin status lists the built-in only while its switch is on.
- AC-8: while ISM and anomaly detection are off in the register, a running node's ISM and AD loops make no store request, on the shared job pool (the default) as on their own threads; turned on, both read again.
- AC-9: an idle node with every switchable plugin off, in the register at start or turned off live, holds no more heap than with every one on, within 16 KiB.
- AC-4: the register sets each flag: its value, or its default when unset; a value the setting refuses leaves the flag as it was.

## Test plan

AC-1 `crates/rest/src/router_tests.rs::a_gated_route_is_absent_while_its_gate_is_off`, seen red with every route live. AC-2 and AC-3 `crates/node/tests/server/boot_plugin_switches.rs`, seen red with the flags never applied. AC-4 `crates/node/src/plugin_gates.rs` tests. AC-5 `boot_plugin_switches.rs::ism_ad_ltr_knn_and_nested_turn_off_and_on_while_the_node_runs`, seen red with those flags never applied. AC-6 `notifications_notifier.rs::an_assembled_node_holds_the_sender_and_it_sends_nothing_while_notifications_are_off`. AC-8 `crates/node/tests/server/plugins_off_reads.rs::ism_and_ad_read_nothing_while_off_and_read_again_once_on`, seen red with the job-pool passes ignoring the switches (`/ad/detectors/_version` and `/ism/managed/_version` read while off). AC-7 `crates/node/tests/it/plugin_builtin.rs::a_built_in_turned_off_keeps_its_routes_and_is_listed_once_turned_on`, seen red with the taken list built from the live routes only. AC-9 `crates/node/tests/plugins_off_memory.rs::plugins_switched_off_hold_no_more_heap_than_on`, its own binary under the counting allocator, seen red with 64 KiB planted in the off node.

## S3 request budget

One GET of the cluster register a node a poll (10 min) and one a change hint, on every node: `cluster_settings.read.requests`. Before, only nodes with the tail overlay on made it, and with the overlay on by default most did. Nothing per index or per request: a request reads one atomic flag.

## Switch

None: following the register is the compatible behaviour, and a flag check costs one relaxed atomic load.

## Risks

A plugin off is still built: its services exist and hold what they did (on an idle node, measured with the counting allocator in a debug build, provisional: 24,897,716 bytes live with all twelve on, 24,897,677 with all off at start, 24,899,379 after turning them off live, so an idle plugin holds nothing of note either way; what a plugin loads on use, such as an ML model, stays until it is unloaded), and its loops tick without a request, so turning it on needs nothing more. A start with ML or notifications off now reads their operator variables (`OSS_ML_TRUSTED_ENDPOINTS`, the notification accounts) too, so a malformed one stops the start where it was skipped before. A request in flight when a plugin turns off finishes.
