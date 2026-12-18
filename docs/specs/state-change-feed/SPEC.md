# Long-poll change feed for metadata caches

## Serves

ADR 0908 (`docs/adr/0908-ebs-metadata-and-membership-without-the-object-store.md` on `feature/ebs-mode`) slice G7 (on `feature/ebs-mode`): once the change stripes live on the `state` role (`serverless.state.metadata.backend: group`, G2a), a node learns that a stripe moved from a held call the group answers when it moves, instead of reading every stripe it uses once a confirm window. On the object store (S3 mode, the default) nothing changes.

## Change

Today `IndexCache` (`crates/node/src/index_cache.rs`) trusts a cached descriptor for `serverless.index_cache.confirm_millis` (5 s) after the stripe its name hashes to was read, then reads that stripe again: one GET a touched stripe a window, up to 16, and an update reaches a node within one window.

Four parts, the first three generic and on `main`:

1. **Deferred transport answers** (`crates/transport/src/server`). A handler may take a `Later` for a request and answer it from another thread; the worker is free at once. A `Later` owns copies of what it needs (writer, request id, action, version), never the request frame. A `Later` dropped unanswered answers an error, so the caller never waits out its timeout. Deferred requests are bounded in the transport (`ServerConfig::max_deferred`; past it the handler gets no `Later` and answers as today) and counted apart from in-flight ones, so a stopping server does not wait for them.
2. **An optional feed on `StateStore`** (`crates/blob/src/state`). `watch(prefix, after, max, hold) -> Ok(None)` by default: the backend has no feed (the object store). A backend with one answers `Changes { events, token, more }` or `TooOld`. Contract: `after: None` answers the head token at once with no events; otherwise the answer lists, in order and at least once, every create, swap and delete of a key under `prefix` after `after` up to `token`. When `more` is false, `token` is at least the backend's committed state when the call arrived (a linearizable start); when `more` is true the page was cut and `token` stops just before the next change, covering no committed state. The backend answers as soon as it has an event, or once `hold` has passed with none; it answers `TooOld` when it cannot list every change under `prefix` (fallen behind its floor, or the prefix is no longer wholly served). `MemState` implements it (bounded ring, condvar); `MeteredState` forwards and counts it as `watch`.
3. **A stripe watcher** (`crates/node/src/stripe_watch.rs`, new). Started by the first lookup that reads a stripe, stopped after a window with no lookup, so an idle node makes no calls. One thread a node long-polls `<base>index-changes/` with `hold = min(window / 3, 20 s)`, each call with its own deadline of `hold` plus the client's attempt time; the bound `hold < window / 2` keeps a confirmation younger than a window. It keeps, per stripe, when an answer naming it last arrived, and two instants:
   - `chain_start`: when the **answer** to the head call (`after: None`) arrived. A stripe read that starts after it sees everything up to the head token. (Taking the head's send time instead would let a change committed between the send and the head's arrival hide from both the view and every answer: both reviews found it.)
   - `confirmed`: the send time of the last answered call with `more` false in an unbroken chain. Its token covers the committed state when it arrived, which is after it was sent.
   `TooOld` or an error breaks the chain; restarts back off from 1 s to 30 s. A slow answer only lets `confirmed` age: past one window the cache reads the stripe as today.
   `IndexCache` consults it when present:
   - **Confirm without a read:** a held stripe view read at `r` is still the stripe's value at `c = confirmed` when `chain_start <= r` and no answer naming the stripe arrived after `r`. Every change committed before `c` is in some answer of the chain or before the head token; one in an answer that arrived before `r` committed before `r`, so the view (a linearizable read from the same store) has it. The view's time becomes `max(at, c)`, and the window is counted from there, as from a read today. An update still reaches a node within one window in the worst case; no timing assumption is added. The proof needs the stripes and the feed on the same linearizable store: the watcher runs only where `ChangeStripes` is on that store.
   - **See changes early:** checked before the fast path: a lookup whose stripe was named in an answer after the entry's stamp reads the stripe again, so an update usually reaches a node within one round trip.
   With no watcher (no feed, or the cache off) the cache behaves and requests exactly as today.
4. **The group's feed** (`feature/ebs-mode` only). `oss_state::Query::Watch { after, prefix, max, hold_ms }` (new wire tag); the Raft core answers it as `Changes` (a ReadIndex read) with `more`, and `TooOld` when the prefix is not wholly served by the range. The node's `Service`, on an empty answer with `hold_ms > 0`, parks a waiter holding the transport `Later`, the prefix and the token, indexed by prefix. After an applied batch it looks only at waiters whose prefix a change in the batch falls under (each prefix of each changed key is looked up among the held prefixes; all waiters only when the changes are no longer kept or the served range moved), and answers them with the page read from what the replica applied (no new ReadIndex: the start was already linearizable). The driver applies everything that arrived as one batch, so changes that land together wake a waiter once; there is no added tick. At its deadline, or when the replica stops leading, a waiter is answered the empty page at its token; a partitioned leader that does not know it was deposed answers at its deadline, and nothing past its token is confirmed. `hold_ms` is clamped to 20 s, under the transport idle timeout. Waiters are bounded (count and bytes); past the bound a watch is answered at once without holding. `GroupStore` implements `StateStore::watch` (`RangeStore` follows when the stripes live on a split range). The deferred answers are written by a few threads of the call handler, never by the group's driver. The node wires the watcher once `ChangeStripes` is on the group (ADR 0908 G2a moves the catalog; the stripes go with it, owned by the metadata thread).

What does not change: the stripe format, `ChangeStripes`, the descriptor store, the blob backend's requests, S3 mode's defaults, the confirm window's default.

## Acceptance criteria

- AC-1: A handler that defers answers from another thread after its worker took the next request; a dropped `Later` answers an error; a stopping server does not wait for deferred requests; a `Later` whose channel closed answers nothing and does not panic; past `max_deferred` no `Later` is handed out.
- AC-2: `StateStore::watch` on `BlobState` is `Ok(None)` and makes no request; `MemState` passes feed checks: head token, every change after a token in order, prefix filter, a cut page with `more`, `TooOld` below its floor, an answer as soon as a change lands while a call holds, an empty answer after `hold`.
- AC-3: With a watcher over a feed-capable store and no change, `IndexCache` lookups for 10 windows read each touched stripe once and never again, and the watcher makes at most one call a `hold`, metered.
- AC-4: With a watcher, a descriptor update another node makes is seen by the next lookup after the watcher's answer arrives, before the window ends.
- AC-5: A chain broken by `TooOld` or an error confirms nothing read before the new chain's start; a change committed between the head call's send and its arrival is never confirmed away (fake clock, delayed head); a page with `more` does not advance `confirmed`.
- AC-6: With no watcher, the cache's requests are byte for byte today's (existing tests unchanged); a node with no lookups for a window has stopped its watcher and makes no calls.
- AC-7 (`feature/ebs-mode`): a `Watch` on a 3-node group over the real transport is answered within one round trip (plus a driver batch) of a write under its prefix, is held up to `hold_ms` with none, holds no transport worker while it waits, a write under another prefix wakes no waiter, and a leader that steps down answers its waiters at their tokens.
- AC-8 (`feature/ebs-mode`): waiters past the count or byte bound are answered at once; `serverless_cost.state_groups.watchers` reports the waiters held; a held watch at the 20 s clamp never trips the client's retry.

## Test plan

AC-1: transport test with a handler that stores the `Later` and answers from a thread; fails if the worker blocks (a second request on the same single-worker lane answers first). AC-2: conformance-style tests over `MemState`; the blob test meters zero. AC-3/4/5: `index_cache` tests with `MemState` + watcher and a fake clock; AC-3 fails red without the confirm path, AC-4 without the early re-read, AC-5 if `chain_start` is ignored. AC-7/8: node state-role tests on three real transports.

## S3 request budget

Unchanged on the blob backend: `watch` is `Ok(None)` and makes no request, and the cache reads stripes as today. With the stripes on the group: zero S3 requests; one held state call a node per `hold` while the node looks indexes up (at a 5 s window: 0.6 a second a node, about 240 a second on a leader at 400 nodes, each one ReadIndex round and one parked waiter of a few hundred bytes), none while it does not; this replaces up to 16 stripe reads a window (3.2 a second a node), plus one stripe read per change seen. A change wakes only the waiters under its prefix, once a batch. A longer window on `group` clusters cuts the call rate in proportion.

## Switch

No new setting. The watcher runs only where the stripes are on a store with a feed, which is the `group` metadata backend; S3 mode is unchanged. The confirm window keeps its meaning (worst-case staleness) and default.

## Risks

- A parked waiter holds a `Later` and a page buffer: bounded by count and bytes, answered at its deadline.
- `hold = window / 3` with a small window means frequent calls; a longer window on `group` clusters is the lever, documented, not defaulted.
- The feed is at-least-once across splits; the watcher only needs "named or not", so duplicates cost one stripe read.

## Review

Two independent reviews (2026-12-18), both **accept with changes**. Both found the head race (chain start must be the head's answer, not its send), now fixed and given AC-5. Taken also: `more` on a cut page (a cut page's token is not the arrival state); a lazy watcher, so an idle node makes no calls; hold below the client attempt and a server clamp; waiters indexed by prefix and coalesced a tick; `TooOld` for a prefix no longer wholly served, with restart backoff; transport-level bound on deferred answers; `view.at = max(at, c)`. They split on where parts 1 to 3 land (one: main as drawn; the other: all on the branch until a second user exists). A third review broke the tie for `main`: the owner asked for main PRs for what is not tied to EBS, parts 1 to 3 name no Raft type, S3 mode stays byte for byte, and part 3 hooks `IndexCache`, which both branches change. Rejected alternatives: polling the stripes on the group (simpler, but a window of latency and the poll cost stays); a lane of parked workers (a thread a waiting node); push notices (subscription state across leader changes); trusting the outstanding call (a lease, against the no-lease rule).
