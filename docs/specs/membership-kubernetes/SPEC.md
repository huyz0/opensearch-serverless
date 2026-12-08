# Kubernetes membership provider

## Serves

[ADR 0105](../../adr/0105-discovery-is-a-provider-with-s3-leases-and-kubernetes-built-in-and-a-plugin-point.md) slice 2 (section 3 and 7, item 2), on the trait of the [membership provider](../membership-provider/SPEC.md). Stage two is not built.

## Change

- A Cargo feature `kubernetes` on `oss-node` (off in the default build) adds `membership_k8s`: `KubernetesProvider`, chosen by `serverless.membership.provider=kubernetes` (a cluster setting read at start; it was `OSS_MEMBERSHIP_PROVIDER`). Without the feature the name is accepted by the settings and refused at boot with a message that names the feature.
- It lists the `EndpointSlice`s of one headless service in the node's namespace (`GET /apis/discovery.k8s.io/v1/namespaces/<ns>/endpointslices?labelSelector=kubernetes.io/service-name=<service>`: `get`, `list`, `watch` only) with the service-account token (re-read for each request, tokens rotate) and the cluster CA, over `ureq` with rustls (already in the build; no async runtime).
- One thread holds the watch (`?watch=true&timeoutSeconds=300`, one JSON event a line). Any event but a bookmark marks the state dirty; the thread then lists again, at most once a second. A closed watch, an error event or `410 Gone` lists again after a jittered backoff (1 to 5 s, doubling to 60 s), so 512 nodes do not list together. Where the watch is refused (403 or 404) the thread lists every poll period instead.
- `poll` answers from memory: `Some(candidates)` when the listed set differs from the one last handed out, `None` otherwise. A candidate is a ready endpoint (`conditions.ready` not false): its address with the port named by `serverless.membership.kubernetes.port_name` (default `transport`, else the slice's first port), and its node id, the pod name from `targetRef`, only when `serverless.membership.kubernetes.pod_name_is_node_id` is true (default false: the deployer sets `node.name` from the downward API). A candidate never causes a connection.
- Cluster settings (read at start; the old `OSS_MEMBERSHIP_K8S_*` variables are ignored with a warning): `serverless.membership.kubernetes.service` (required with this provider; a DNS label, else the node uses the leases alone), `.namespace` (a DNS label; default: the service-account namespace file), `.port_name`, `.pod_name_is_node_id`. Environment variables that stay, because they decide where the token goes or name node-local files: `OSS_MEMBERSHIP_K8S_API` (default `https://kubernetes.default.svc`), `_TOKEN_FILE`, `_CA_FILE` (defaults: the service-account mount).
- Not built here: the headless-service DNS fallback (a refused watch lists on the period instead), the end-to-end join measurement and the default decision (slice 4); the real-API-server run is `scripts/k8s-membership.sh`.

## Acceptance criteria

- AC-1: a list answer with ready and not-ready endpoints of two slices gives the ready ones as candidates, address `ip:port` from the named port or the first, with the pod name as node id only when asked.
- AC-2: `poll` is a call into memory (no request is made by it) and answers `None` until the listed set changes, then `Some` once.
- AC-3: a watch event leads to one new list; a burst of events inside one second leads to one list.
- AC-4: a list that fails, a watch that closes, an error event and a `410` each lead to a new list after the backoff, never in a tight loop (a fake API counts requests over a simulated run).
- AC-5: a watch refused with 403 makes the thread list every poll period and never ask for a watch again before a success.
- AC-6: the request carries `Authorization: Bearer <token file contents>` read fresh each time, the label selector for the service and the namespace.
- AC-7: a malformed answer (not JSON, no `items`) changes nothing and is counted as a failure for the backoff.
- AC-8: settings: `kubernetes` without a service is refused; without the Cargo feature boot refuses the name; the namespace default reads the mounted file.
- AC-9: the CA file's certificates are the trust roots (a PEM with two certificates yields two roots; a file with none is refused).

## Test plan

A std `TcpListener` fake of the API in the test module serving recorded answers (list, watch stream, 403, 410, garbage), checked for the request line and headers it receives. Each seen failing against a provider that lists nothing. TLS is not exercised: a real API server is not in the sandbox.

## S3 request budget

None: the provider makes no blob request. Requests to the platform API are one watch a node and one list per change, at most one a second, jittered on failure.

## Switch

`serverless.membership.provider`, default `s3-lease`; the feature is off in the default build. The default decision is slice 4, on a real cluster's join measurements.

## Risks

- A real API server's TLS and watch behaviour are unverified in the sandbox: the join measurement and a kind run (slice 4) are where that shows.
- RBAC for `endpointslices` `get`, `list`, `watch` must be granted by the deployer.
