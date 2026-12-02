# 0105: Discovery is a provider: S3 leases by default, Kubernetes built in, and a `membership` plugin point

**Status:** Proposed, 2026-12-02. Two independent review rounds so far, both rejecting. Round 1 (a 5-minute lease renewal made live nodes look dead; takeover does not consult `is_live`; the lease carries load, drain and ramp state; the mixed-fleet guard was not checkable; the handshake cannot carry a proof to Java peers; a misquoted ADR 0080 amendment) cut the scope to discovery only. Round 2 (a 60 s backstop broke the digest's freshness and slowed dead-lease detection; "refresh at once" was unspecified; the ADR 0080 amendment missed the rule it collides with) removed the backstop and the proof action and tightened the amendments, in this text. Not built; nothing is built until it is accepted. A third review of this text is still to run; acceptance and the stage-two decision are Huy's.

## Context

Huy asked (2026-12-02) whether a new node can announce and be found through the platform instead of S3 (on Kubernetes, the API server already knows every pod, its address and its readiness), and whether membership can be a plugin point so other platforms need no change to the node.

Today one object, the node's lease register ([ADR 0015](0015-cluster-crate-and-node-leases.md)), does four jobs, and the code's actual dependence on each matters:

| Job | How it works now | Can a provider take it over? |
|---|---|---|
| **Discovery:** who exists, where | peers read the members index and the lease digest every refresh; a joiner reads once and announces to up to 256 peers, and a peer that does not know the sender re-reads at most once a second (`lease_announce.rs`) | **yes** |
| **State peers read:** roles, load (`held`, `cap`), drain, `ramp_permille`, `search_since`, `node_log` | carried in the lease and the digest; consumed by placement, hand-off (ADR 0034), ramp (ADR 0074) and retirement (ADR 0048) | no: a provider does not carry them |
| **Takeover gate:** may a taker revoke | `Membership::revoke` swaps in a revoked copy only if the lease has **expired**; both takeover paths call it (`heads/store.rs`, `heads/bucket.rs`). `LivenessOracle::is_live` is read only by the health route | no: it rests on the lease clock |
| **Takeover record:** the write-log epochs a successor replays | named in the lease before an epoch's first blob | no |

Fencing never rests on the clock: a lapsed holder loses to its successor on the conditional creates and swaps of the write log and shard heads. The fleet view is advisory (`lease_announce.rs`: nothing that decides ownership consults the view it fills).

Cost, from the enforced rows `lease.idle.*` in [request-budgets](../request-budgets.md): an idle node that is not the digest writer makes 360 swaps and 719 reads an hour, **6 PUT and 12 GET a minute**; the digest writer at three nodes makes 720 swaps and 1,800 reads, and its reads grow with the fleet (`360 × (N + 2)` an hour). Of a non-writer's 18 a minute, 6 are the renewal and 12 are discovery (members index and digest).

## Decision

### 1. This ADR moves discovery only; the lease, its cadence, the digest, revoke and takeover stay exactly as they are

A **membership provider** reports **candidates**: node id (when the platform can name it), address, and a change token. It does not report liveness, load, drain or ramp, and never grants or denies a takeover. **It does not add an address to the fleet view.** An address enters the view only through a lease, as today.

What a provider does: **it tells the node something changed, and names who.** The node then runs the refresh it already has, through the same gate the announce uses (`ANNOUNCE_GAP`, 1 s: at most one refresh a gap, further changes coalesced into one waiting refresh), so no provider, however it flaps, can make a node refresh more than once a second. If the candidate carries a node id the refresh also reads that one lease (`lease-<id>`: a derived key, one GET, never a LIST), so a joiner is seen even before the members index names it.

Nothing else moves. The refresh cadence stays `refresh_every()` (a third of the TTL, 10 s) **on every node**, because dead-lease detection, `dead_with_epochs`, the digest's freshness (a copy is reused only while half a lifetime is left, and a digest older than that has its leases skipped) and the proactive takeover all ride on it. The lease renewal, the digest writer, the members index, `revoke`, `is_live` and every `lease.*` row are untouched, so a mixed Rust and Java fleet needs no guard and nothing a Java node reads changes. Names the code change honestly: the refresh call gains a second trigger; its body and its cadence do not change.

**A candidate that has no lease yet** (a pod is ready before the node has enrolled) is retried by the node after 1, 2 and 4 s (three attempts, each through the same gate), then ignored until the normal period finds it. A candidate is never dialled, and no request body goes to an address that is not in a lease.

```
trait MembershipProvider: Send + Sync {
    fn start(&self, me: &Candidate) -> Result<Candidates, ProviderError>;   // announce self, first list
    fn poll(&self, after: Token) -> Result<Option<Candidates>, ProviderError>; // returns at once; None = no change
    fn stop(&self, me: &Candidate);                                          // leave now, best effort
}
```

`Candidates` is bounded by `max_members` (512 by default, ADR 0015). One node thread calls `poll` at the provider's declared period (1 to 30 s, default 2 s); for an in-tree or plugin provider that is a call into memory or to a local socket, **never a store request**. A provider with a real watch holds it on its own thread and answers `poll` from what it has.

**S3 effect of stage one: none, by design, and this ADR claims none.** What stage one buys is join latency (section 5) and the extension point. The request saving Huy asked about needs the second stage (section 6).

### 2. What a provider can and cannot cause

1. **No second owner, whatever the provider says**: it supplies hints; ownership is the CAS on the write log and head, and the takeover gate is the lease.
2. **A wrong list costs at most one refresh a second and one lease GET a named candidate**, with the retry rule above (three attempts per candidate, and a candidate that keeps failing is held out for a minute). A rogue endpoint listed by someone with RBAC on endpoint slices can cause those reads and nothing else: it receives no connection from this node, because only lease addresses are dialled. A name that is not a valid node id is dropped.
3. **A provider that errors, hangs or lists nothing changes nothing.** The node's own refresh cadence is always running, so the fallback is simply today's behaviour; no snapshot is ever emptied by a provider. A list is a trigger, not a replacement, so there is no "shrunken list" rule to get wrong.

### 3. Providers

| Provider | Where | Default |
|---|---|---|
| `s3-lease` | in tree, today's behaviour: no push, polling only | **on**: the default, the behaviour every existing test pins |
| `kubernetes` | in tree, a Cargo feature and `serverless.membership.provider=kubernetes` | off until the join measurements of section 7 hold (the switch rule) |
| external | a plugin on the `membership` point (section 4) | off |

`kubernetes` lists and watches the `EndpointSlice`s of the node's headless service in its own namespace (`get`, `list`, `watch` only; service-account token and cluster CA from the pod's mounts), one thread holding the watch, no async runtime. A `410 Gone` re-lists with jittered backoff so 512 nodes do not re-list together. Headless-service DNS is the fallback where the watch is not permitted (polled, no push). The node's readiness (`/health`) is the pod's readiness. The node id is the pod name when the deployer sets `node.name` from the downward API; otherwise a candidate carries no id and only triggers a refresh. Two clusters on one Kubernetes cluster use different services. The HTTP and TLS crate choice (the S3 client's `ureq` with rustls is the candidate) is a slice-2 decision under the `architecture` skill and `cargo deny`, not made here.

### 4. The `membership` plugin point and its tiers

A new point in the [ADR 0080](0080-one-plugin-system-three-tiers.md) catalogue: `membership`, version 1, `effectful`, the three calls above as bytes in and out, **unary**, so section 3's contract (one call, one deadline) is unchanged.

| Tier | Allowed | Why |
|---|---|---|
| `native` | **yes** | trusted code may own a thread and a socket, so the library holds its platform watch itself and answers `poll` from memory |
| `grpc` | **yes**, unary `Poll` on a local socket | the sidecar holds the credentials and the watch; the node calls it on loopback every `poll` period |
| `wasm` | **no** | no socket or file in the sandbox, and `egress` is one bounded HTTPS call with no watch and no way to read a service-account token |

**It is not on the request path.** Every consumer reads the in-memory view, and `poll` only decides when to refresh it. The node waits for `start` up to `serverless.membership.start_deadline` (10 s) and then starts on its own lease reads, which are always there.

**Who calls it:** a host thread, started once at boot for the one chosen provider, calling it like any other plugin call: the watchdog, the bulkhead and the crash-loop guard of ADR 0080 section 6 apply to a native `poll`, and a library that faults takes the node with it, the tier's known cost.

**Amendments to ADR 0080 and its spec, stated:**
(a) Section 5's rule "the host starts no timer, no health check and no poll for any plugin" and `docs/specs/plugin-system/SPEC.md` AC-12 ("no timer or health poll is started for any plugin", the gRPC test server seeing one `Describe` and nothing else) gain one exception: **the one chosen `membership` provider is polled by the host at its declared period.** A plugin not chosen, and every other point, keeps the rule. The Consequences line "Rules out: a plugin-owned timer" is unaffected (the host owns this timer). `plugins_idle.rs` keeps its no-provider scenario as it is and gains a provider scenario asserting zero blob requests and only `poll` calls. The row `plugins.idle.requests` (blob requests, 0) is unchanged; a row `membership.poll.requests` (blob requests per hour with a provider chosen, 0) is added.
(b) The catalogue gains the `membership` row.
(c) What is new in failure handling, not a restatement of section 6: a failed `poll` counts toward the plugin's breaker, and an open breaker costs nothing, because the lease cadence never stops. Probing on the poll tick follows the breaker's own schedule (30 s open window, doubling to 5 minutes).

### 5. Failure

| What went wrong | Effect | Answer |
|---|---|---|
| Kubernetes API down or watch broken | no pushes | today's 10 s refresh finds changes, exactly as now |
| API returns an empty or wrong list | none: a list only triggers refreshes | bounded by the 1 s gate and the per-candidate retry |
| A candidate with no lease | nothing to read | retried 1, 2, 4 s, then ignored until the normal period |
| Rogue endpoint listed | at most the bounded lease reads | no connection to it is ever made |
| Provider flaps | refresh once a second at most | the gate coalesces |
| Plugin provider crashes or malforms | one failed `poll` | breaker; the node runs on its leases (native fault: the tier's cost) |
| Crash of a node | found at expiry by the lease, exactly as today | **not faster**; early revoke (ADR 0016, off by default) unchanged |

## Consequences

- **Join latency (estimate, unmeasured):** a pod enters the slice when ready; peers hear by the watch and refresh within the 1 s gate, usually a second or two after readiness, and read the new lease directly. Against the announce path another thread is tuning (already about a second on a healthy peer), the gain is **not seconds off the happy path**: it is a join seen by every peer, not only the 256 the joiner could reach, and a fleet that no longer waits up to 10 s when an announce is lost. Only a measurement on a real cluster can say more.
- **S3 requests: unchanged in stage one** (see section 1). The headline saving is stage two.
- **Mixed Rust and Java fleets are unaffected.** No new transport action, no change a Java node must make.
- **A new gate on refresh** (a second trigger, coalesced) and a host-polled plugin point are the whole change surface; both are small and testable with a fake provider and a simulated clock.
- **Budget rows added in the first slice:** `membership.poll.requests` (0 blob requests), and a join-cost row with a provider (the one lease GET); the existing `lease.idle.*` rows are the pinned old behaviour of `s3-lease` and stay.
- **Acceptance:** `docs/adr/README.md` asks an independent review that finds no core requirement broken; none has yet. The spec (`docs/specs/membership-provider/SPEC.md`, with `AC-n`) is the first slice's first commit.

### 6. The second stage: replacing the lease's liveness and the digest (needs its own ADR and Huy's decision)

Cutting idle membership toward zero means the lease is renewed rarely or never, and the digest goes. **This cannot be done by stretching renewals**: with a 30 s TTL a live node's lease would read as expired most of the time, so every taker could revoke it, every Java peer would call it dead, and the refresh would classify it as dead and feed the reapers. It needs at least: a provider-assisted `revoke` (a `dead` verdict allowing a revoke before expiry, with hysteresis and a rate bound against handover storms, since readiness can fail on a pause or on lost API access); a way for `held`, `cap`, drain, `ramp_permille` and `search_since` to reach peers without the lease (a transport status call); a faster dead-lease path for `dead_with_epochs` and the proactive takeover; a deterministic ban where Java nodes share the bucket (a cluster setting); an authenticated peer identity for addresses that did not come from a lease (the transport authenticates requests but not the server, and the Java handshake cannot carry a proof, so this needs a Rust-only action and a decision about relays); and a stated crash-takeover latency. **Recommendation: build stage one, measure join on a real cluster, then decide stage two on what is left to save.**

### 7. Slices after acceptance (each spec-first)

1. The spec; the trait; `s3-lease` behind it with every `lease.*` row unchanged; the coalescing gate; the candidate retry; the budget rows.
2. The `kubernetes` provider against a recorded API fake; a kind-cluster run if the sandbox allows it; join latency measured and recorded as provisional.
3. The `membership` plugin point on native and gRPC, with the ADR 0080 and `plugin-system` spec edits above.
4. The default decision, on measurements, in its own change.
