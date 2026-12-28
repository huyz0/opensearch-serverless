# The lease digest twice a period in a large fleet

## Serves

The state-propagation budget (S3 cost of membership): lease reads under `cluster/members/` that grow with the square of the fleet. Ported from the EBS branch (e9b78ddf, 2d83f07a), decided there by two independent reviews. The mechanism is the same on main: one node reads every lease and writes the digest; the rest read the digest.

## Change

The digest writer reads every lease once a period at its own phase. An owner that renewed just after sits in the digest nearly a period old, and every reader whose phase falls later finds that copy under half a lifetime and reads the lease itself: reads that grow with the square of the fleet (on the branch's simulated clock, 268k an hour at 100 nodes against a floor of about 54k). Of the options measured there, two reviews agreed on writing the digest every sixth of a lifetime from a fleet size up, behind a setting; holding reader copies longer was split and is not built.

- **Setting.** `serverless.lease.digest.fast_min_members` (node scope, dynamic, default 20, 0 never), registered beside the other lease settings and put in force by the lease thread from the cluster settings it follows (a bad value keeps the pace in force, with a warning).
- **Writer.** From that many live members observed, the writer writes every sixth of a lifetime (`writes_digest`) and keeps another node's live, unrevoked copy until its owner's renewal plus a third of the lifetime it stamped (`digest_keeps`), reading again only leases due a renewal.
- **Lease thread.** It asks `Membership::digest_due` (no request) at each tick and refreshes between periods when it says so.

Not changed on main: everything below the fleet size (the usual pace), the members index, the lease lifetime and periods, and the peer view (still off).

## Acceptance criteria

- AC-1: from the set fleet size, the digest writer is due a sixth of a lifetime after its write (asking makes no request) and only it; it keeps a copy without a read until its owner is due a renewal, and drops a dead owner by its expiry; below the size, or at 0, the usual pace.
- AC-2: on a simulated idle hour of 20 nodes with spread phases, at the fast pace no reader reads a lease and the writer reads each once a period, for one digest write more a period (budget rows `lease.digest_fast.idle_hour.gets`, `lease.digest_fast.idle_hour_extra.puts`).
- AC-3: the lease thread refreshes the writer between periods when its write is due; the setting sets the pace and a bad value keeps it.

## Test plan

- AC-1: `crates/cluster/tests/it/leases/digest_pace.rs`.
- AC-2: `crates/cluster/tests/it/leases/phase.rs`.
- AC-3: `crates/node/src/boot/renew_pace_tests.rs`.

## S3 request budget

From 20 live members: one digest PUT more a period per cluster (180 an hour), constant in fleet size; lease reads fall (simulated: 20 nodes 17,331 to at most 11,570 GETs an hour; 100 nodes about 268k to 57k on the branch). Below 20 members: unchanged. Provisional: simulated clock.

## Switch

`serverless.lease.digest.fast_min_members` (cluster setting, node scope, dynamic, default 20, 0 never). On by default from 20 members because the GETs saved there are about 2.5 times the price of the extra PUT (a PUT priced at about 12.5 GETs; break-even 14 to 16 nodes).

## Risks

- A revocation that leaves the lease listed (an early revoke, or a release whose index swap failed) is not seen by the digest writer until the owner's renewal plus a third of the lifetime it stamped: up to about half a lifetime after the revoke, against a third before, and longer for a lease stamped long. A revoke that unlists the node (`revoke_dead`) is unaffected. The view decides no ownership (takeovers read the lease), so this delays only who looks live; a reader holding a copy never takes an older copy from the digest, so only a reader with no copy sees it later. Test: `a_revocation_still_listed_shows_by_the_first_write_after_the_owner_is_due`.
- A node restarted with a new ephemeral id inside the hold window is listed with its old copy until that copy's due time.
- Idle fleets just above 20 members pay the PUT before reads fall much; on by default anyway because at 20 the reads saved are about 2.5 times its price, and the later revocation delays no takeover.
- An owner whose renewal falls at the very millisecond of a write is read twice that period.
- Numbers come from a simulated clock, not a booted fleet.
