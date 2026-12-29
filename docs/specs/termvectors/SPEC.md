# `_termvectors`

## Serves

Stock compatibility for `GET|POST /{index}/_termvectors[/{id}]` (`client.termvectors`): a document's terms, with their frequencies, positions and offsets, and the shard's field and term statistics. The stock-compatibility sweep listed it as missing and cheap. Two independent design reviews both chose to compute the vectors from the document's `_source` on the shard its id routes to, opened as `_explain` opens it, with no new transport action and no stored term vectors. Storing term vectors at write time was rejected: it grows every segment for an API few callers use.

## Change

- `/{index}/_termvectors/{id}` answers `{"_index","_id","_version","found","took","term_vectors"}` as `TermVectorsResponse#toXContent` writes it. No field here stores term vectors, so each field's are computed from `_source` as stock computes them for a field that stores none (`TermVectorsService.generateTermVectors`): the source parsed against the mapping and each field inverted as indexing inverts it, recording positions and offsets of every field as stock's in-memory index of the document does (a keyword's one token included). Only this path records them; what a write indexes is unchanged.
- Every `text` and `keyword` field the document holds is answered by default, as stock's `isValidField` keeps only string fields; `fields` (a parameter or a body list, names or `*` patterns) narrows them. Metadata fields are left out.
- `_version` is the live document's; 0 for an artificial or missing one, as stock leaves it.
- `field_statistics` (default on) adds the field's `sum_doc_freq`, `doc_count` and `sum_ttf` over the shard; `term_statistics` (default off) adds each term's `doc_freq` and `ttf`. `positions` and `offsets` (default on) can be left out. `payloads` is read and has no effect: no field here indexes payloads.
- `/{index}/_termvectors` with a `doc` body analyses an artificial document; its answer has no `_id` and `_version` 0, and it is routed as the id `_artificial`.
- The shard is the one a write of the id routes to, or `routing`, opened as a routed search opens it, through the same search admission; writes acknowledged and not yet published are seen.
- A missing document answers 200 with `found: false` and no `term_vectors`, as stock does.
- Refused with 400: `filter` and `per_field_analyzer`; a source the mapping refuses; a request with neither an id nor `doc`; a field whose analyzer is pinned; a field past 10,000 tokens (`index.analyze.max_token_count`'s default) or an answer past 100,000; a name that resolves to several indices; any other body key.
- The routes are authorised as `indices:data/read/tv` on the index. Document-level security permits only stored documents with field_statistics=false and term_statistics=false; statistics and artificial documents are refused 403 with security_exception. Within that subset the lookup is narrowed, so a document the role does not see is not found. Where field-level security hides or masks a field the request is refused with 403.

## Acceptance criteria

- AC-1: a stored document answers `_version` 1, and its text field its analysed terms in byte order, each with `term_freq` and `tokens` of `position`, `start_offset` and `end_offset`, and with `term_statistics` each term's `doc_freq`; the field statistics' `doc_count` lies between 1 and the index's document count.
- AC-2: by default the answer holds the string fields (a keyword's whole value as one term with its position and offsets, a long none), and no term statistics; `positions`, `offsets` and `field_statistics` set false leave only `term_freq`.
- AC-3: a missing document answers 200 `found: false` and `_version` 0 without `term_vectors`.
- AC-4: an artificial `doc` answers its analysed terms, `found: true`, `_version` 0 and no `_id`.
- AC-5: `filter`, `per_field_analyzer`, a source the mapping refuses, a request with no id and no `doc`, and a field past 10,000 tokens are 400.
- AC-6: once its shards are open, 60 calls send fewer than 20 store requests in all (the node's own lease and membership traffic) and no LIST.
- AC-7: under document-level security, stored requests with both statistics flags false find visible documents and hide others; default/explicit statistics and artificial documents are 403 security_exception. An index off the grant or a role hiding/masking fields is 403.

## Test plan

`crates/node/tests/it/termvectors_api.rs` (AC-1 to AC-6), `crates/node/tests/server/boot_security_dls.rs` and `boot_security_fls.rs` (AC-7); unit tests in `crates/doc/src/lucene/term_vectors.rs` (terms, positions and offsets of an inverted source) and `crates/search/src/termvectors_api.rs` (field patterns).

## S3 request budget

One shard open, the same as a routed search or `_explain` of that shard: none when it is open. The `_id` lookup, the stored source and the statistics read the pages the open shard already reads.

## CPU and memory

One `_id` lookup, one source parsed and inverted as a write inverts it, and one terms-dictionary seek per term when `term_statistics` is asked. The body is at most 1 MiB, and an answer at most 100,000 tokens.

## Risks

- Stock answers a field that stores term vectors from what it stored; no field here stores them, so a document indexed under an older mapping is analysed under the current one.
- A `routing_required` index asked without `routing` looks on the id's shard and answers `found: false`, where stock answers `routing_missing_exception`.
