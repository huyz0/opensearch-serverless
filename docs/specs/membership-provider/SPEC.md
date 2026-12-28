# Membership provider: the trait, S3 leases behind it, and the coalesced refresh trigger

## Serves

[ADR 0105](../../adr/0105-discovery-is-a-provider-with-s3-leases-and-kubernetes-built-in-and-a-plugin-point.md) slice 1 (section 7, item 1). Builds on [node leases](../node-leases/SPEC.md) and the announce gate in `lease_announce.rs`. Stage two (replacing lease liveness) is not accepted and is not built here.

## Change

- `oss-cluster` gains `provider`: `Candidate` (node id when the platform can name it, address), `Candidates` (a change token and at most `max_members` candidates), `ProviderError`, and `MembershipProvider` with `start`, `poll`, `stop` and the declared `period` (`None` for a provider with nothing to poll).
- `S3LeaseProvider`, the default (`s3-lease`): lists nothing, never reports a change, declares no period. It is today's behaviour behind the trait: with it chosen the node starts no provider thread and no request or timer exists that did not before.
- `Trigger`, a pure state machine over a caller-supplied clock: a reported change wants one refresh; refreshes run at most once a gap (1 s, the announce's `ANNOUNCE_GAP`), further changes inside the gap coalesce into one waiting refresh. A candidate carrying a valid node id is also read (`lease-<id>`, a derived key) by that refresh. A candidate whose lease is not there yet is retried after 1, 2 and 4 s, each through the same gate, then held out for 60 s.
- `Membership::refresh_naming(ids)`: today's `refresh`, and in addition the named leases that the members index does not list. `refresh()` is `refresh_naming(&[])`; its body, cadence and requests do not change. A named lease that is missing is never pruned or marked (no marker create).
- `oss-node` gains `ProviderLoop`: a host thread that calls `poll` at the provider's period (clamped to 1 to 30 s, default 2 s), feeds the `Trigger`, and calls `Membership::refresh_naming` when it says so. Started only for a provider that declares a period. `stop` is called when the node leaves.
- Settings: `serverless.membership.provider` (`OSS_MEMBERSHIP_PROVIDER` until ADR 0197 moved it to the register, default `s3-lease`; an unknown name refuses boot) and `serverless.membership.poll_ms` (`OSS_MEMBERSHIP_POLL_MS`, 1,000 to 30,000, default 2,000).
- Not changed: the lease, its renewal and cadence, the digest, the members index, `revoke`, `is_live`, every `lease.*` row, the announce and its handler (another thread owns them), the wire. A provider never adds an address to the fleet view; an address enters only through a lease.

## Acceptance criteria

- AC-1: `S3LeaseProvider` lists no candidate, reports no change on any `poll`, declares no period, and `stop` does nothing; with it chosen `ProviderLoop::start` starts no thread.
- AC-2: any number of changes inside one gap cause one refresh at the first and at most one more when the gap ends; over any window of `g` seconds the trigger allows at most `g + 1` refreshes, checked on a simulated clock with 10,000 changes.
- AC-3: a lease whose id the members index does not list is live in the view after `refresh_naming` of its id, at the cost of that lease's one GET beyond the refresh's own; a lease the index lists and a name that repeats it cost no extra read.
- AC-4: a missing named lease leaves the index, the lease register and the view as they were (no marker, no swap, no prune); a name that is not a valid node id is dropped before any request.
- AC-5: a candidate whose lease is missing is retried after 1 s, 2 s and 4 s (three retries, each only when the gate allows), then held out for 60 s during which listing it again starts nothing; after that it is tried again.
- AC-6: more than `max_members` candidates in one list keep the first `max_members`; the trigger never holds more than that many pending or held-out entries.
- AC-7: a `poll` that errors changes nothing: no refresh, no entry added, the loop keeps its period. A candidate list that is empty never shrinks the view (a list is a trigger, not a replacement).
- AC-8: a provider's address is never entered in the view: after a refresh for a candidate whose lease is missing, `Membership::current()` does not hold it.
- AC-9: the poll period is clamped to 1 to 30 s whatever the provider declares; `ProviderLoop` calls `poll` once a period on a simulated clock and never in between.
- AC-10: an hour of polling at 2 s (1,800 polls) with a provider that never reports a change makes 0 blob requests of any kind (row `membership.poll.requests`); one reported change with one new candidate costs one refresh and one lease GET (row `membership.join.extra_gets`); 0 LIST either way.
- AC-11: the two settings are read from the environment, default to `s3-lease` and 2,000 ms, refuse an unknown provider name and a period outside 1,000 to 30,000.
- AC-12: the lease rows are unchanged: `lease.idle.*` still hold with the default provider chosen (the existing test, unedited).

## Test plan

`crates/cluster/src/provider/` unit tests for AC-1, 2, 4 (name check), 5, 6 on the simulated clock; `crates/cluster/tests/it/leases/provider.rs` over the emulator for AC-3, 4, 8, 10 with the metering store; `crates/node/src/provider_loop.rs` unit tests with a fake provider and a fake target for AC-7, 9 and the thread-less AC-1; `boot/config` tests for AC-11. Each is written first and seen red against a stub that does nothing.

## S3 request budget

Rows added to [request-budgets](../../request-budgets.md): `membership.poll.requests` (blob requests an hour with a provider chosen and no change, 0) and `membership.join.extra_gets` (the GETs one provider-reported join costs beyond a refresh, 1). A refresh the trigger starts is the refresh the node already has, so it adds the requests of one refresh at most once a second and only when a provider reports a change; the default provider reports none, so the default adds nothing. 0 LIST.

## Switch

`serverless.membership.provider`, default `s3-lease`. The default decision for another provider is slice 4, on measurements.

## Risks

- A flapping provider makes a refresh a second: bounded by the gate (AC-2), and a refresh is the cost the announce already allows.
- The announce handler has a gate of its own, so a node may refresh twice a second (one from each source) until the announce gate is shared; both are bounded and the sharing is a follow-up after the announce thread's change lands.
- A provider thread that hangs inside `poll` stops its own retries only; the node's cadence is untouched.
