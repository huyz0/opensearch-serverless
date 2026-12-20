# Holder routing and peer read-through

Status: decided 2026-12-08 after two design reviews and a tie-break (first slice, and the shard lookup).

## Problem

Plan item 3 (/mnt/project-files/design/ebs-plan.md): "Searches go to nodes that hold a confirmed copy. A search node without the shard reads through from a peer." In hybrid mode S3 holds every commit, so a cold searcher is correct today, only slower: every foreground miss is an S3 GET while its background copier fills local disk (peer-first since docs/specs/ebs-peer-reads slice 1). In EBS-only mode (opt-in, still answering 501, docs/specs/ebs-opt-in) there is no S3 copy, so a searcher that holds nothing cannot serve at all. This item is the read side EBS-only needs, and a latency win for cold searchers in hybrid.

## Today

- A Rust node runs every shard of a search it receives itself. There is no Rust-to-Rust per-shard search routing. `internal:serverless/search/shard` answers a Java coordinator's last-resort ask for a shard the node owns, with a limited query and aggregation set (crates/transport/src/actions/search_shard, about 3,300 lines, behind `OSS_SEARCH_SHARD_ACTION`). Which node gets a search is the client's or load balancer's choice.
- A search node's store is `LocalFirst` over S3 (crates/blob/src/copy/local_first.rs): a range inside an extent held on local disk is read from disk, anything else from S3. `HedgedGets` (crates/blob/src/hedge_get.rs) can re-send a slow ranged S3 GET of at most 1 MiB.
- An open calls `LocalCopies::opened(shard, files)`, which queues the commit's extents for the background copier. The copier asks same-zone peers first (`PeerReads`: candidates from `oss_cluster::copies::peer_candidates`, the gate's own pick plus the next 2, a 300 ms deadline, a negative cache by peer and shard), then S3. Peer bytes are footer-checked (docs/specs/ebs-extent-checksums).
- A peer serves only ranges inside extents it holds (`BlobReadHandler` on its own lane, `serverless.copies.peer_reads.workers`/`.queue`); a part-held range answers NotFound.
- Holders are picked by the writer's gate from a rendezvous ranking over live search leases. In hybrid with the default rule (2 copies, S3 counted as one), one holder per shard, often in another zone than a given searcher.

## Costs that decide the design

- Same-AZ traffic between instances is free; cross-AZ costs about $0.02/GB billed. One 8 MiB part across zones costs about 400 S3 GETs. So in hybrid mode a peer read only pays within a zone; in EBS-only mode any zone, since there is nothing else.
- No new state-store or S3 request to find holders (METADATA COST GUARD): a searcher finds candidates from what it holds (leases, the descriptor it caches, the shard's owner).
- A foreground miss is on the user's latency path; a peer that does not answer must cost at most a short delay before S3 (hybrid).

## Questions and options

**H1. What "searches go to holders" means.**
- (a) Shard-level fan-out: a node receiving a search sends each shard's query phase to a node holding it (a holder, or the writer) over a full shard-search action, and reduces the answers, as stock does. Needs every query, aggregation, sort, highlight, scroll and PIT feature on the wire, a fetch phase, and new request budgets; today's action covers a subset for the Java shell.
- (b) Bring the bytes to the searcher: the node receiving the search still runs it, and a foreground miss reads from a same-zone holder before S3 (peer read-through), on top of the copier's peer-first copies. In EBS-only mode, holders in any zone, and no S3.
- (c) Steer the client: answer which nodes hold which shards (for example in `_cat/shards` or a search-preference hint), so a load balancer can send an index's searches to its holders. No data-path change; depends on clients.
- (d) A mix: (b) now, (c) as a small add, (a) only once EBS-only is accepted and measured to need it.

**H2. How a foreground miss finds its shard and peers** (for (b)). `LocalFirst` sees a blob key and a range, not a shard.
- (a) The copier's queue knows it: every extent an open queued is in a batch that names its shard. A miss looks the key and range up among queued and in-flight extents (a map key to batch, kept while queued), and asks that shard's candidates. Extents not queued (evicted after copy, or never opened through `opened`) go to S3.
- (b) A key-to-shards map in `Named` for every open shard: covers evicted extents too, costs memory per extent and a lock per miss.
- (c) The search passes its shard down to the store (a scoped context at open/search time): exact, but threads a shard through store APIs shared with the writer and the Java-format readers.

**H3. Waiting on a peer in the foreground.**
- (a) Hedge: ask the peer first, send the S3 GET after a short delay (the `HedgedGets` delay, or a fixed 20-50 ms) if the peer has not answered; first answer wins. In EBS-only, no hedge, and a longer deadline.
- (b) Peer only up to its deadline (300 ms today), then S3.
- (c) S3 first, peer as the hedge: saves no GETs, only tail latency.

**H4. Range shape.** A foreground read is usually a small range (a page). The peer action reads at most 1 MiB a call.
- (a) Read exactly the range asked from the peer.
- (b) Read the whole extent from the peer into local disk (as the copier would), serving the range from it: one peer call fills the cache, but the first read waits for more bytes.

**H5. Switch and default.** `serverless.copies.peer_reads` gains `read_through` (implies `copies`), dynamic, default stays `off` until a cold-search p99 measurement (emulator, provisional) shows a win without a regression elsewhere. Or a separate setting.

**H6. Zones.** As docs/specs/ebs-peer-reads Q3: hybrid reads only from holders whose lease zone equals the searcher's (both known); EBS-only any zone. Open: whether EBS-only prefers same-zone holders first (yes seems obvious) and how it orders the rest.

## Out of scope

EBS-only's refusal path when no holder answers (part of lifting the 501), the quorum log (item 4), refresh lag (item 5), and the writer's own opens.

## Decision

- **H1: (b) now** (both reviews). The node receiving a search still runs it; a foreground miss reads from a peer before S3. Shard fan-out (a) waits until EBS-only is accepted and measured to need it: there it ships results instead of bytes across zones. A holder hint (c) is optional, later, from the same candidate function with no request.
- **H2: the shard comes from the blob key** (tie-break). `Whole` and `Packed` keys are `{base}segments/{index}#{uuid}#{shard}/...` (crates/format/src/keys.rs), so the miss path parses the index, uuid and shard with no state and no lock. Node-pack keys (`{base}packs/{node}/...`) name no shard: in slice 1 they go to S3 and are counted. If the count matters, a shard tag in `Named`'s refs is looked up with `try_lock` only (contention goes to S3). Never block on `Named`: its lock is held across file deletes, `make_room`, let-go and fsyncs (both reviews' concern, confirmed by the tie-break).
- **H3: sequential** (both reviews): peer first with a short foreground deadline (25 ms, a constant until measured), then S3 once through the existing `HedgedGets` (never stacked hedges, never more S3 GETs than today). A fast NotFound, busy or unavailable goes to S3 at once. The copier's negative cache (`PeerReads` misses) is shared; a foreground timeout notes the peer slow. Its own timed peer, not the copier's 300 ms one.
- **H4: (a), the exact range** (both reviews), at most 1 MiB (one peer call) and inside one extent; `ByteRange::Full` never goes to a peer. Fall back to S3 only before the first byte reaches the sink. Foreground bytes never enter `Extents` or local disk: the copier fills it. Ranged peer bytes carry no footer check: the same trust as reading local disk, since a holder's extents were checked when copied (revisit before EBS-only depends on it).
- **H5:** `serverless.copies.peer_reads` gains `read_through`, which implies `copies` (the `FleetPeers` check for exactly `copies` must accept it). Dynamic, read per miss, default `off`.
- **H6:** hybrid reads only from peers whose zone equals the searcher's (both known). EBS-only, when built: same zone first, then the rest in ranking order, more peers, no S3 leg, a longer deadline.
- **First slice (tie-break, with both reviews' guards):** build read-through behind the switch, and run the same lookup with the switch off as a shadow: count the foreground misses a same-zone candidate not in the negative cache would have been asked for, with no peer call. Report the copier's existing peer stats beside it. A second slice measures cold-search p99, S3 GETs and holder-lane busy answers on the emulator (provisional) before any default.

## Slices

- **1, read-through:** a `PeerFirst` store in crates/node as `LocalFirst`'s remote (`LocalFirst(local, PeerFirst(HedgedGets(S3)))`), key parsing, the shared misses, the deadline, the shadow counter, the setting value, stats.
- **2, measure:** emulator cold-search p99, GETs per cold search, hit and miss reasons, lane busy rate. Default decided from these.
- **3 (optional):** the holder hint. **4:** EBS-only ordering, with lifting the 501.

## Findings (slice 1)

- **Node packs hold a small shard's bytes.** In the booted three-node test with packs on (the default), every range a search missed was in a node pack (`packs/<node>/e=...`), so read-through asked no peer and counted `packs`. The test of AC-2 turns packs off (`OSS_NODE_PACKS=false`, which is still read from the environment). Slice 2 measures the `packs` share against the `shadow` share; if packs dominate, the shard tag of H2 (looked up with `try_lock` only, or a map of pack ranges to shards beside `Named`, filled where `opened` names them) comes before any default.
- **One peer a read, not two:** a foreground read asks the first candidate not cooling down and then S3, so a hung peer costs at most one deadline.
- **One call a read** (slice 1's code reviews, then slice 2's two design reviews, which agreed): the copier's peer store sends one call a buffer, and the reader's buffers are 64 KiB, so slice 1 asked a peer only for ranges that fit one call. The emulator then showed 38 of 46 cold shard misses longer than that (24 of them the 256 KiB prefetch block, all at most 1 MiB). The read store (`PeerBlobStore::one_call`) now asks the whole range, at most 1 MiB, in one call: the transport holds the whole answer in a frame it reserved before the sink sees a byte, so no staging buffer and no resume from S3 are needed, and a failed call still leaves S3 one clean GET. It hands the bytes on a buffer at a time. A range whose first byte the peer holds but not its end answers invalid range, counted `crossing`; it cools only that blob on that peer (60 s), since the peer may hold the shard's other blobs. A first byte the peer does not hold stays not found and cools the shard.
- **Foreground misses are kept apart** (both code reviews): a read checks the copier's misses and its own, and writes only its own, so a 25 ms deadline or a range crossing extents never keeps the copier from a peer (which would cost extent GETs). The caller's own refusal or argument error cools no peer.
- **Timeouts are told by time and kind:** the transport answers a timeout and an unreachable peer alike (unavailable), so an unavailable answer that took at least the deadline counts as `timed_out` and cools the peer as slow (60 s); other answers cool as their kind does, whatever they took.
- **Shadow cost:** the shadow lookup (the candidate ranking) runs on every miss while the value is off; slice 2 measures its CPU, and caches candidates per lease and settings generation if it shows.

## Measurement (slice 2)

`crates/node/tests/ebs_read_through_measure.rs`, run by hand (`MEASURE_DOCS=20000`, debug build). Provisional: one sandbox, the fs store, every node on one machine. Three nodes load 10 batches of 20,000 documents into an index of two shards, each batch published once a holder confirms it; a fourth node joins cold (its own copies paced to a crawl) and runs 40 match searches.

| fleet | cold node S3 GETs | asked a peer / hits | packs | p50 / max |
|---|---|---|---|---|
| packs on, `copies` (shadow 40) | 51 | 0 / 0 | 6 | 1.8 / 21.9 ms |
| packs off, `copies` (shadow 46) | 50 | 0 / 0 | 0 | 1.7 / 21.2 ms |
| packs off, `read_through` | 5 | 46 / 46 (38 over 64 KiB) | 0 | 1.6 / 35.0 ms |
| packs on, `read_through` | 11 | 40 / 40 (32 over 64 KiB) | 6 | 1.9 / 61.9 ms |

- S3 GETs of a cold searcher fall about tenfold with packs off and fivefold with packs on; no peer timed out, was busy or held a range in part.
- The slowest search (the max of 40) is slower here because the fs store answers in microseconds where S3 takes tens of milliseconds to a first byte; latency is not what this sandbox can show. A default needs the same run against an emulator with S3-like latency, or RustFS.
- Packs are 6 of 46 misses (13%) in this workload, below the trigger: build the pack-range-to-shard lookup before any default only if packs reach about 20% of misses on a workload of many small indices (the booted three-node test had nothing but packs).
- Before the 2nd slice's change (one call a buffer), the same `read_through` run asked 8 of 46 misses and cut GETs 50 to 43.

Open before any default (code reviews of slice 2):
- A 1 MiB answer is likelier than a 64 KiB one to pass the 25 ms deadline (holder disk, lane queue, transfer), and a timeout cools the peer for every read for 60 s. `large_timed_out` counts it; the latency run decides between a deadline that grows with length and a large-read timeout that cools only large reads.
- A holder answers the bytes of a range it holds only in part, which the searcher then drops; a "whole range or nothing" flag on the request would save that lane time. No `crossing` was seen, so it waits for real counts.
- The searcher's own transport pool refusing a 1 MiB answer reads as the peer busy (cools it 2 s).

## Acceptance criteria

- AC-1: (Slice 1, as every AC here.) With the setting `off` or `copies`, no foreground peer call, and every existing request-count test passes unchanged; the shadow counter counts the misses a same-zone candidate would have been asked for.
- AC-2: With `read_through`, a same-zone peer holding the extent and the extent not local, a ranged GET of at most 1 MiB inside it makes 0 S3 GETs and 1 peer call, with the same bytes.
- AC-3: A peer NotFound costs exactly 1 S3 GET, sent without waiting for the deadline; a second miss of that shard within the cooldown asks no peer.
- AC-4: A hung peer delays the miss by at most the deadline plus slack, then exactly 1 S3 GET; later misses skip that peer.
- AC-5: No peer call for a whole GET, a range over 1 MiB, a node-pack key, another zone, or a zoneless lease on either side.
- AC-6: With `read_through`, the copier still copies peer-first.
- AC-7: The miss path never takes `Named`'s lock (a test holds it and a miss still completes).
- AC-8: Node stats show foreground asks, hits, bytes, S3 GETs avoided, misses by reason, the shadow count, and node-pack misses.
- AC-9: Switching back to `off` stops peer calls at the next miss.

