# Membership seeds: a first fleet view from seed addresses, then from random peers

## Serves

ADR 0908 slice G3 (on `feature/ebs-mode`, M2 "Membership"), under [ADR 0105](../../adr/0105-discovery-is-a-provider-with-s3-leases-and-kubernetes-built-in-and-a-plugin-point.md)'s provider seam. Builds on the [peer view](../peer-view/SPEC.md). Not EBS-only: any cluster may select it; `s3-lease` stays the default.

## Change

- `oss-cluster` gains the provider name `seeds` (`SeedsProvider`, nothing to poll). `Membership::refresh_from_peer` takes a peer's view on a node that has never read the fleet, even one that would be the digest writer: such a node cannot know it writes the digest. Once it holds a view the digest rule is unchanged.
- `oss-transport`'s client gains `identify(address, deadline)`: the node id and ephemeral id the peer gives in its transport handshake, so a call to an address known before its node (a seed) can be signed to its recipient.
- `oss-node`: the bootstrap value `discovery.seed_hosts` (`OSS_DISCOVERY_SEED_HOSTS`; stock key, a node setting read before any cluster setting can be), read only with the `seeds` provider: `host`, `host:port`, `host:low-high` (the first port; stock probes each) or `[ipv6]:port`, default port 9300, at most 64; with `seeds` a bad entry refuses the start, with another provider the key is not read. With `serverless.membership.provider: seeds` the node takes fleet views from peers (as `serverless.lease.peer_view` does), and when its view holds no peer (a joiner, or a node that lost every peer) it asks the seeds in turn from a random one, at most two a pull, each seed under one pull timeout shared by its resolution, handshakes and ask, at up to 8 resolved addresses a name; an address that answers as this node, or as no node, is passed over. A host name is resolved when asked, on its own thread, at most one resolution a host. A pull that got no view makes the seeds wait before the next ask, 1 s doubling to 60 s, cleared by a view. `seeds` with no seed hosts is a warning and runs on peers' views alone.
- The join read at start goes through the view source whenever there is one, so a node with `serverless.lease.peer_view` and no seeds also asks there first; its view holds no peer yet, so it reads the store as before.
- Not changed: the default provider (`s3-lease`), the lease, its renewal and liveness, takeover, the digest writer once a view is held, the announce, every `lease.*` request-budget row. A seed's view is advisory exactly as a peer's is.

## Acceptance criteria

- AC-1: a node that has never read the fleet takes a young view from a peer or seed with no store request, even with the lowest id; its next refresh, now knowing it writes the digest, reads the store.
- AC-2: `identify` names the node id and ephemeral id of the process at an address and keeps the socket; a closed port is refused.
- AC-3: `discovery.seed_hosts` is read as `host:port` entries with the default port, an IPv6 form, at most 64; a port range gives its first port; with `seeds` a malformed entry or a longer list refuses the start, and with another provider the key is not read; the provider `seeds` is selected by name from the environment and from the cluster register, with no warning, and `s3-lease` stays the default.
- AC-4: seeds are asked in turn from the one a roll picks; a host name resolves to its addresses; a resolution running blocks only its own host, and one past its timeout is no answer; rounds with no view wait 1 s, then twice as long each time up to 60 s, and a view clears the wait.
- AC-5: booted over the real transport with three nodes on the store's leases, a joiner with `seeds` (one live seed, one dead port) knows the fleet when `start` returns and has made at least 4 fewer store GETs than the same joiner reading the store; afterwards the joiner and the fleet see each other.
- AC-6: the `seeds` provider polls nothing, lists nothing, and is a name `by_name` and the membership seam know.

## Test plan

AC-1 failed first against the digest-writer rule (the joiner read the store). AC-2 failed to compile without `identify`. AC-5 failed first with "membership provider [seeds] is not one of s3-lease, kubernetes", and before the seeds were asked in turn it failed one run in four, the dead seed picked twice.

## S3 request budget

A joiner with `seeds` skips the join read (the members index GET and one GET a lease) when a seed answers; otherwise unchanged. Later refreshes cost what the peer view's rows say. No new request, no LIST.

## Switch

`serverless.membership.provider: seeds` (cluster setting read at start); default `s3-lease`. An `ebs` cluster with no bucket is the case it is for (ADR 0908 G2b moves leases onto the state role).

## Risks

- Trust: a seed is operator configuration, and who answers there is believed: the handshake's node id is not authenticated and the view answer carries no MAC, as for any peer view. Whoever answers at a seed address can hand a joiner made-up members, which the joiner then pulls from; it cannot fence or take a shard, since ownership reads the lease itself. Views still originate from some node's store read until leases move to the state role.
- A node alone in its view with only dead seeds holds the lease thread up to two pull timeouts (at most 1 s) a round, and a round at most once per backoff (up to 60 s).
- Review (2026-12-18): two independent reviews, both "merge after fixes"; the fixes taken are the port range and provider-only parsing, the resolver's default stack, every resolved address with self skipped, per-host resolution, the backoff, the empty-id check and the trust note above.
