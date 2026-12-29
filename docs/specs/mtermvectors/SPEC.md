# `_mtermvectors`

## Serves

Stock compatibility for `GET|POST /_mtermvectors` and `/{index}/_mtermvectors` (`RestMultiTermVectorsAction`, `MultiTermVectorsRequest#add` and `MultiTermVectorsResponse#toXContent` at 3.10.0). Clients that fetch several documents' vectors at once answered 400 "no handler found". Each item is answered as [`_termvectors`](../termvectors/SPEC.md) answers one document, so an item costs what one `_termvectors` call costs, and the request is capped.

## Change

- The body holds `docs` (objects, each a `_termvectors` body plus `_index` and `_id`), `ids` (ids of the path's index), or both, and `parameters` (a `_termvectors` body every item starts from). The URL takes `_termvectors`'s parameters and `ids`, comma-separated. An item names its index, or takes the path's.
- The answer is `{"docs":[...]}`, one entry per item in order: `_termvectors`'s answer, or `_index`, `_id` and an `error` object when that item fails (an index that does not exist, a document refused). One item's failure never fails the others.
- A request with no item, an item with no index, one with neither an id nor a `doc`, or one with both is refused 400, as stock's validation refuses it. A failed item writes `_id`, `null` for an artificial document, as stock does.
- **Differs:** a path index that does not exist fails the whole request (404) rather than each item; `_index` and `_id` inside `parameters` are refused 400 rather than setting every item's.
- **Differs:** at most 100 items; more is refused 400. An artificial document in `parameters` is shared by the items, never copied for each. Stock has no cap, and each item analyzes a document and may open a shard.
- **Differs:** with security on, the path names the index, every item names that index or none, and the route is `indices:data/read/mtv`. `/_mtermvectors` without an index is refused 403 under security, whatever the role, with a reason naming the path index, and an item naming another index fails with a 403 `security_exception`. Under field-level security every item fails, as `_termvectors` refuses. With DLS each item requires a stored document and both statistics flags false; unsafe defaults or item overrides receive a typed 403 error without failing safe items.

No switch: the old behaviour was a refusal.

## Acceptance criteria

- AC-1: `POST /docs/_mtermvectors` with `docs` naming ids `a` and `b`, the first with `fields:["t"]`, answers both documents' vectors in order, the same terms `_termvectors` answers for each, and an artificial `doc` item answers its analyzed terms.
- AC-2: `ids` in the body, or `?ids=a,c` on the URL, with `parameters` or URL options (`fields=t&positions=false`), answers each id with those options.
- AC-3: an item naming an index that does not exist answers an `error` entry with its `_index` and `_id` (`null` for an artificial document) while the other items answer; a missing id answers `found: false`.
- AC-4: no item, an item with no index on `/_mtermvectors`, an item with neither id nor doc, one with both, an unknown key, and 101 items are each refused 400.
- AC-5: once the shards are open, 20 `_mtermvectors` calls of three items each send fewer than 20 store requests, none a LIST.
- AC-6: with security on, `/{index}/_mtermvectors` is `indices:data/read/mtv`.
- AC-7: with security on, a DLS role's `_mtermvectors` finds a visible document, answers a hidden one `found: false`, and fails an item naming another index with a `security_exception` entry; `/_mtermvectors` is refused 403 for the role and for an admin; under field-level security every item fails with a `security_exception` entry. DLS items additionally use only the stored-document/statistics-free subset; unsafe per-item overrides are refused independently.

## Test plan

`crates/node/tests/it/termvectors_api.rs` (AC-1 to AC-5) over the emulated cluster rig `_termvectors` is tested on; AC-6 in `crates/node/src/security_authz/tests.rs`; AC-7 in `crates/node/tests/server/boot_security_dls.rs` and `boot_security_fls.rs`.

## S3 request budget

Each item makes the requests one `_termvectors` call makes: none once its shard is open, and a shard open (its plan and opening reads, as `_explain`'s) otherwise. At most 100 items, so at most 100 shard opens in the worst case; the shard cache shares one open among items on the same shard.

## CPU and memory

Each item analyzes one document (at most 10,000 tokens, `_termvectors`'s bound) and is written to the stream before the next is computed, so memory is one item's answer at a time.
