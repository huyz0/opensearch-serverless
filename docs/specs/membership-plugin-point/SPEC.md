# The membership plugin point

## Serves

[ADR 0105](../../adr/0105-discovery-is-a-provider-with-s3-leases-and-kubernetes-built-in-and-a-plugin-point.md) slice 3 (sections 4 and 7, item 3), on the [membership provider](../membership-provider/SPEC.md) trait and the [plugin system](../plugin-system/SPEC.md). WebAssembly is excluded by the ADR; stage two is not built.

## Change

- `oss-ext`: the catalogue gains `membership`, version 1, effectful, served on `native` and `grpc` only (`max_in` 4 KiB, `max_out` 1 MiB), and the point's codec (`oss_ext::membership`): a call is `start(me)`, `poll(token)` or `stop(me)`, an answer is a token and, when the set changed, the candidates (at most 1,024, each id and address at most 256 bytes). Version byte first, every length checked against its bound before allocation, trailing bytes refused, as the `lifecycle` codec.
- `oss-node`: `PluginProvider` adapts a ready plugin that serves `membership` to the `MembershipProvider` trait. `serverless.membership.provider=plugin:<id>` (`serverless.membership.provider (was OSS_MEMBERSHIP_PROVIDER)`) chooses it; the poll period is `serverless.membership.poll_ms` as for any provider. The provider loop of the first slice is the host thread that polls it, through the plugin's guard (bulkhead, breaker, watchdog, panic fence) like any other call; a failed poll counts toward the plugin's breaker and an open breaker makes no call and no request.
- A plugin the setting names that is missing, refused, or does not serve the point is logged and the node runs on its own lease reads, as with any provider that errors. `start` runs on the provider thread, never at boot, so a slow plugin delays nothing.
- ADR 0080 and the plugin-system spec are amended as ADR 0105 section 4 says: the catalogue row, section 5's "the host starts no timer, no health check and no poll" and AC-12 gain the one exception (the one chosen `membership` provider is polled by the host at its period).
- Not changed: the lease, the trigger gate, the other points, the other tiers, any plugin's state or capability. A membership plugin asks for no capability.

## Acceptance criteria

- AC-1: the catalogue lists `membership` with those ceilings; a manifest naming it is accepted on `native` and `grpc` and refused on `wasm` naming the point and the tier; every other row is unchanged.
- AC-2: the codec round-trips every call and answer, matches a golden vector byte for byte, refuses a wrong version, a short or trailing input, a part or a list over its bound, and bad UTF-8, each before allocating the oversized part.
- AC-3: with a plugin that serves it, `start` and `poll` and `stop` reach the plugin as the `membership` point with the encoded call; an unchanged poll gives `None`, a changed one gives the candidates; an answer that does not decode is `Malformed`, a failed call is `Unavailable`; a candidate with an empty id has no id.
- AC-4: five failed polls in a row open the plugin's breaker, and while it is open the provider makes no call to the plugin (a counter in the plugin) and answers `Unavailable`.
- AC-5: an hour of polls at 2 s (1,800) through the provider loop makes 0 blob requests (row `membership.poll.requests`) and exactly 1,800 calls to the plugin plus the start.
- AC-6: `plugin:<id>` is read by the settings with an id of the plugin system's form and refused otherwise; the provider the boot resolves for an id that is missing, refused or not serving the point is none, with a reason.
- AC-7: the amended text: ADR 0080's catalogue has the `membership` row and the exception, and the plugin-system spec's AC-12 names it (checked by review; the tree checks cover only the links).

## Test plan

`crates/ext/tests/it/membership.rs` for AC-1 and AC-2 (red against a catalogue without the row and a codec that accepts what the criterion refuses). `crates/node/src/plugins/membership_tests.rs` for AC-3 to AC-6 with a linked-in plugin, the registry's guard and the emulator's meter. gRPC and the dynamic library carry the same bytes through `NativeInstance::call`; the existing conformance of those adapters covers the transport, and no membership-specific gRPC server is added here.

## S3 request budget

None added. `membership.poll.requests` (0 blob requests an hour with a provider chosen) gains a plugin-provider scenario. The plugin may open its own sockets (it is trusted code or a sidecar); the node makes no request on its behalf.

## Switch

`serverless.membership.provider`, default `s3-lease`; a plugin provider is chosen only by naming it.

## Risks

- A native membership library that faults takes the node with it, the tier's known cost (ADR 0080 section 6).
- The poll calls run on one host thread: a plugin that never returns stalls its own polls only; the watchdog marks it stuck and the node's cadence is untouched.
