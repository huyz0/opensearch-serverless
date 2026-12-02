# Plugin switches persisted in the cluster register

## Serves

Settings are persisted, as stock's are: a plugin switch is set with `PUT /_cluster/settings`, not with an environment variable on each node. The environment keeps what `opensearch.yml` holds in stock: where the store is, who the node is, its memory.

## Change

`oss_node::boot::persisted::node_config` builds the node's configuration. Each moved knob (`moved()`: the `serverless.<plugin>.enabled` switches of AD, ISM, ISM history, ML, SQL, PPL, LTR, async search, notifications, observability, reports, gRPC and native plugins, and k-NN and nested where the coordinator is built; and `serverless.lease.ttl_millis`, the Java shell's key for the lease lifetime, which replaces `OSS_LEASE_TTL_MS`) is read from one GET of the cluster register at start, or takes its registered default. The order is register, then default; the environment variable it replaced is ignored, with a warning naming the setting. `main.rs` calls it. `NodeConfig::from_lookup` is unchanged, so tests that build a configuration directly still do.

Not changed: the switches are still read once, at start (making them live is the next change); the log-window settings; `OSS_SECURITY`, which stays in the environment.

## Acceptance criteria

- AC-1: a moved variable set in the environment does not change the configuration, and a warning names the variable and its setting.
- AC-2: the register's value of a moved setting decides it, whatever the environment says; an unset key takes its default.
- AC-3: a register value the setting refuses takes the default, and a warning names the key.
- AC-4: a variable that did not move is still read from the environment.
- AC-5: every moved knob is registered, and the configuration built with nothing set is the same before and after the move (no default changed).
- AC-7: the lease lifetime comes from `serverless.lease.ttl_millis` at start, or its 60 s default, and the renewal cadence follows it; `OSS_LEASE_TTL_MS` is ignored.
- AC-8: a lease lifetime under 3 s in the register is refused and named, and the default taken: each renewal is one register swap, so the register cannot set a node to renew every millisecond.
- AC-6: `node_config` reads the register through the configured store: a value written there decides the knob; no register gives the defaults; a register that cannot be read, or an environment the configuration refuses, stops the start.

## Test plan

`crates/node/src/boot/persisted_tests.rs`, one test a criterion (AC-6 four). AC-1, AC-2 and AC-6's first test were seen to fail with the environment passed through unchanged.

## S3 request budget

One GET of the cluster register a node start. Nothing per index, nothing per request.

## Switch

None: the move is the compatible behaviour (stock persists these). An operator who set `OSS_SQL=false` sees the warning at start and sets `serverless.sql.enabled: false` once for the cluster.

## Risks

A deployment that turned a plugin off in the environment gets it back on until the cluster setting is set; the warning at start names it. The lease lifetime is read at start only, never live: its renewal cadence, drain settle, reservation lifetimes and the transport replay window are sized from it for the process's run, so a change rolls out with a restart. Each lease carries the expiry its holder stamped, so nodes on different lifetimes mid-rollout still judge each other correctly. A store that is down at start now stops the start one step earlier than before.
