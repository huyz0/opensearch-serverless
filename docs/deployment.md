# Deployment: roles and ingress

A node serves the roles `OSS_ROLES` names. Every node runs the same binary and coordinates any request it receives; the roles say what else it does.

| `OSS_ROLES` | The node |
|---|---|
| unset, empty, or `ingest,search` | Takes writes and serves searches (the default; one pool is enough to start). |
| `ingest` | Takes writes and owns shards: opens them, takes a dead node's, publishes. Writers do not push their recent writes to it. |
| `search` | Serves searches and reads from published segments, and receives the writers' pushes of recent writes. Owns no shard and takes none. |
| `none` | Coordinates only: it routes each request and holds nothing. |

## What a node without a role does

- **No `ingest`:** it opens no shard, takes no dead node's shards, and never writes a log. A write that reaches it goes to the owner among the live `ingest` nodes (the same rendezvous every node computes over the same leases). With no `ingest` node alive, the write fails 503 `unavailable_shards_exception` and no shard is opened.
- **No `search`:** writers never push to it. It still answers a search sent to it, from published segments, so a search through it may not see a write the `search` pool already holds in its tail overlay. Send searches to the `search` pool.

Roles are read at start; changing them takes a restart. A node's lease names them, so peers see a change within a lease refresh.

## Two pools behind one ingress

Run two groups of nodes with the same `OSS_CLUSTER`, store and base, one with `OSS_ROLES=ingest` and one with `OSS_ROLES=search`, behind one ingress that splits by path and method:

| Requests | Pool |
|---|---|
| `POST /_bulk`, `POST /{index}/_bulk`, `PUT`, `POST` and `DELETE` on `/{index}/_doc/*`, `/{index}/_create/*`, `/{index}/_update/*`, `POST /{index}/_delete_by_query` | `ingest` |
| `GET` and `POST` on `/_search`, `/{index}/_search`, `/_msearch`, `/{index}/_count`, `/_pit`, `GET /{index}/_doc/*` | `search` |
| Index and cluster administration, `_cat`, `_cluster`, `_serverless` | either |

No proxy needs to know which node owns a shard: each node forwards to the owner. The split only decides which pool carries the write and search load, so each scales on its own and a search burst does not take write capacity.

An ingress that sends everything to one pool needs no split: with both roles on every node, the node that receives a request routes it.

## Limits

- An `ingest`-only node is not sent the writers' pushes, so a search through it is not measured against the tail overlay; keep searches on the `search` pool.
- Readers are not chosen by role for a search fan-out yet: a search is served by the node it reaches.

## Stopping a node: what an operator wires

Client traffic is the operator's to steer; peer traffic the node recovers itself. For a pod under Kubernetes:

1. **`preStop`: `POST /_serverless/drain`.** It marks the node not ready and answers after `OSS_DRAIN_SETTLE_MS`. `GET /_serverless/ready` then answers 503, so the readiness probe fails and the endpoint is removed from external routing. Keep the `preStop` at least that long, so no client reaches the node after it starts to stop. With EBS copy confirmations on, the drain answers at once and the hook polls `GET /_serverless/drain` until it says `drained: true`: the node's held shards are kept elsewhere first.
2. **`SIGTERM` (sent after `preStop`).** The node, in this order: tells every peer it is leaving (`internal:serverless/lease/leave`, no store request, at most 2 s), so none places a shard on it; stops its HTTP server after the requests in flight; keeps answering peers' forwarded writes while it publishes and gives back each shard it holds, retrying a shard that took a write meanwhile; refuses a late forwarded write for a shard it no longer holds with a not-owner answer, which the sender retries on whoever the head names; answers the requests its transport has taken (up to 2 s); releases its lease; exits `0`. A peer whose forward finds a departed owner refused places the group again once.
3. **`terminationGracePeriodSeconds`** (or the supervisor's stop timeout) at least `serverless.lifecycle.retire_timeout_millis` (default 25 s) plus 5 s of grace, plus the `preStop`, plus `serverless.lifecycle.stop_drain_millis` when set (an upper bound: the stop drain counts from the `preStop`'s drain). A node cut off earlier leaves its shards to the lease, and peers take them over within about a second of a refused forward (`serverless.lease.early_revoke`), not a lease lifetime. Meanwhile a write to such a shard whose forward sent nothing waits for the new owner, up to `serverless.write.hold_millis` (dynamic, default 10000; 0 answers 503 at once), instead of answering 503. A whole zone lost to a timeout, not a refusal, waits out the lease (60 s) only when heartbeat verdicts are off. With `serverless.lease.heartbeat: verdict` and `serverless.lease.heartbeat.zone_verdict: true` (both dynamic, and the defaults since measured on fleets; `off` and `false` turn them off), the lost zone's leases are revoked once each has missed two renewals, 40 s after its last renewal plus the skew margin, about 18 s before it would expire. Under `verdict` a node also holds its own lease good only until its last landed renewal plus two thirds of its lifetime, so in an object store outage an EBS holder stops confirming copies about 20 s sooner than with the heartbeat off.
4. **No `preStop`.** Where nothing drains the node before `SIGTERM` (an Auto Scaling group or systemd unit behind an ALB that steers by health checks, a pod without the operator), set the cluster setting `serverless.lifecycle.stop_drain_millis` (default 0, off; at most 60 s). On `SIGTERM` the node then drains first, as `POST /_serverless/drain` does, and keeps serving and renewing for that long, counted from any earlier drain, so the load balancer's checks fail before it stops; then it retires as above. Size it to the load balancer: for an ALB, the health check's interval times its unhealthy threshold plus one interval (with a tuned 5 s interval and a threshold of 2, about 15 s; the ALB defaults of 30 s and 2 need about 90 s, past the cap, so tune the check); 5 to 10 s for a Kubernetes endpoint. An Auto Scaling group attached to its target group deregisters the instance itself and needs none. A node still warming, or stopped with `SIGINT`, does not wait.
5. **Exit status.** `0`: every shard given back or left to the lease (busy shards); `1`: a shard failed to publish or the deadline passed; a second signal ends the process at once with `130`.

A crash (`SIGKILL`, a lost node) needs nothing from the operator: peers revoke the lease on a refused connect and take its shards over; a restart under the same node id takes the lease over when the old port refuses.
