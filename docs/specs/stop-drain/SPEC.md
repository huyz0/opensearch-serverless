# A stopped node drains before it retires

## Serves

The goal that a node loss costs write latency, not errors (see [host-loss-writes](../host-loss-writes/SPEC.md)). It covers the planned stop of a node behind a load balancer that has no `preStop` drain: an Auto Scaling group instance or a systemd unit behind an ALB that steers by health checks only, or a Kubernetes pod without the operator.

## Change

On `SIGTERM` a node retires at once: it says `lease/leave` to its peers, stops its HTTP server and gives its shards back. A load balancer that learns of the stop only from failed health checks goes on sending to the node until enough checks fail, and those requests are refused. The operator's `preStop` (`POST /_serverless/drain`) avoids this; other deployments have no such hook.

This change:

- **Setting.** `serverless.lifecycle.stop_drain_millis` is a cluster setting, node scope, 0 to 60,000, default 0, read at node start. It sits beside `serverless.lifecycle.retire_timeout_millis`. It is independent of `serverless.lease.drain_settle_millis`, which is sized to the lease (the fleet seeing the `search` role go). This wait is sized to the load balancer: health-check interval times its unhealthy threshold, or an ingress's endpoint propagation.
- **Drain on `SIGTERM`.** When set, a node told to stop by `SIGTERM` first drains as `POST /_serverless/drain` does, through the same `routes::begin`: readiness answers 503, the lease drops `search` at its next renewal, and plugins hear `node.stopping` once. It keeps serving and renewing, and waits what is left of the setting since its drain started. Then it retires as before. The retire deadline starts after the wait.
- **No wait when there is nothing to wait for:**
  - a drain that started earlier (an operator's `preStop`) counts towards the wait;
  - a node still warming was never ready, so it does not wait or drain, even if drained earlier;
  - `SIGINT` (Ctrl-C at a terminal) does not wait.
- **A bad register value** is warned about at start and reads as 0, rather than stopping the start: off is how a node always stopped.
- **Second signal.** The wait runs on the main thread, so a second signal still ends the process at once with status 130.

Not changed: the retire, the lease leave, the exit statuses, and `POST /_serverless/drain`. The HTTP server does not add `Connection: close` while it drains.

## Acceptance criteria

- AC-1: with the setting at 0, a stop does not drain: readiness stays ready and no `node.stopping` is published.
- AC-2: with the setting at N, a stop of a ready node drains it (readiness 503, `draining`), publishes `node.stopping` once, and leaves the whole N to wait.
- AC-3: a node that started to drain earlier waits only what is left of N since then, and publishes nothing more.
- AC-4: a node still warming does not wait, drained earlier or not.
- AC-5: the setting is read from the cluster register at node start; absent, it is 0.
- AC-6: the binary drains on `SIGTERM` (readiness 503 during the wait, exit 0 after at least the wait) and retires at once on `SIGINT`.

## Test plan

- AC-1 to AC-4: `crates/node/src/lifecycle/stop_tests.rs`, over a `Readiness` and a recording event bus. Removing the `begin` call fails AC-2; dropping the elapsed time from the remainder fails AC-3; removing the warming check fails AC-4.
- AC-2 booted: `a_stop_drain_answers_not_ready_and_keeps_serving_for_its_wait` in `crates/node/tests/server/boot_retire.rs` (a write is served during the wait; a second call waits nothing).
- AC-5: `a_node_reads_the_register_once_at_start` and `a_node_with_no_register_takes_the_defaults` in `crates/node/src/boot/persisted_tests.rs`.
- AC-6: `the_binary_drains_on_sigterm_and_not_on_sigint` in `crates/node/tests/server/boot_retire.rs`; swapping the signals or dropping the call in `main.rs` fails it.

## S3 request budget

Unchanged. The wait makes no store request; the lease renews at its usual cadence, and the renewal that drops `search` is one the node makes anyway.

## Switch

`serverless.lifecycle.stop_drain_millis`, default 0 (off). Two independent reviews agreed on off: Kubernetes' default 30 s grace is already used by the 25 s retire plus 5 s, so any default wait turns a clean retire into a `SIGKILL`; the operator's `preStop` already drains; an Auto Scaling group attached to its target group already deregisters the instance before termination. Suggested values are in [deployment](../../deployment.md#stopping-a-node-what-an-operator-wires).

## Risks

- A wait longer than the supervisor's grace less the retire is cut by `SIGKILL`: the node's shards then fall to the lease. The deployment doc states the grace to set.
- A load balancer that reuses keep-alive connections to the node may send on them during the wait; the node still serves them.
