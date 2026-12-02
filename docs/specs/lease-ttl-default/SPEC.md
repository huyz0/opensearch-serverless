# The default lease lifetime is 60 s

## Serves

The cost rule that requests scale with nodes and bytes. Renewing the lease is 85% of an idle node's requests (measured on three nodes over RustFS, provisional: 6 lease PUT a minute of 24 requests; about $1.30 a node a month, about $13,000 a month at 10,000 nodes). The renewal is a third of the lifetime, so the lifetime is the lever. Huy chose 60 s over 30 s and 90 s on 2026-12-02.

## Change

- `OSS_LEASE_TTL_MS` defaults to 60,000 (was 30,000). The renewal period (a third of it) is 20 s and the fleet read (`OSS_LEASE_REFRESH_MS`, unset: the renewal period) is 20 s. Both halve: 3 lease PUT and about 6 lease and digest GET a minute for a node.
- The setting is unchanged: `OSS_LEASE_TTL_MS=30000` is the old behaviour, and every test that sets a TTL still pins it.
- What follows the lifetime: a node that dies without releasing its lease is taken over after up to 60 s (was 30 s), plus up to one fleet read (20 s) before a peer sees it; a graceful stop still releases at once, and a join is still seen in about a second (the announce). The takeover is by compare-and-swap as before, so a slower detection never risks a second writer. The transport signature window and an alias reservation are one lifetime and so 60 s; the reclaim drain default (two thirds of the lifetime, at most 60 s) is 40 s.

## Acceptance criteria

- AC-1: with nothing set, the lease lifetime is 60,000 ms, a node renews every 20 s and reads the fleet as often as it renews.
- AC-2: a lifetime set by `OSS_LEASE_TTL_MS` is used as set, and one below 3 ms is refused by name.

## S3 request budget

An idle node's lease PUT falls from 6 to 3 a minute and its lease and digest GET by half, about 85% of the idle cost halved (provisional, measured live in the thread).

## Switch

`OSS_LEASE_TTL_MS`. The default is on for everyone because the measured downside is a slower takeover of a crashed node, which the owner accepted.
