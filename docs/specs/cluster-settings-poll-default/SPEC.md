# Cluster settings poll default

## Serves

The owner's standing decision of 2026-12-02: the cluster-settings poll defaults to 10 s and stays configurable; 120 s was judged too late. Related: [ADR 0013](../../adr/0013-settings-registry.md), [live-plugin-switches](../live-plugin-switches/SPEC.md), [request-budgets](../../request-budgets.md) row `cluster_settings.read.requests`.

## Change

`OSS_CLUSTER_SETTINGS_POLL_MS` defaults to 10,000 (was 600,000). Its bounds (1 ms to 1 hour) and the change hint and digest probe that make a peer's change land sooner are unchanged. The docs that say "10 min" say "10 s".

## Acceptance criteria

- AC-1: with no override, a node's `meta.poll_millis` is 10,000; an override within 1 to 3,600,000 is taken and one outside it is refused naming the variable.
- AC-2: the register read stays one GET per poll (the existing budget row), so a node's standing cost is 6 GETs a minute.

## Test plan

AC-1 `crates/node/src/boot/config/tests.rs`, the default assertion changed first and seen red against 600,000. AC-2 the existing `cluster_live.rs::a_read_of_the_register_is_one_request`, unchanged.

## S3 request budget

One GET per node per poll, so 6 a minute and 8,640 a day for a node (was 0.1 a minute, 144 a day): 300 nodes make about 2.6 million GETs a day, roughly 1 USD a day at the list price of 0.0004 USD per 1,000 GETs, counted against the state propagation budget (under 1%). CPU: one small read and a generation compare per poll, with nothing applied when the generation has not moved.

## Switch

The variable itself: a deployment that wants fewer requests raises it. No other switch, because the default is an owner decision.

## Risks

Standing request cost rises 60 times for an idle cluster; the budget row and this spec state it. Tests that idle for more than 10 s with a request counter would see a poll; none is known and the node tests will show it.
