# 0193: Compliance read and write history, per document, raised at the node's render seams

Status: accepted (three independent reviews, 2026-12-08)

## Context

The stock security plugin's `compliance` configuration records document reads and writes, not just requests:

- `COMPLIANCE_DOC_READ`: one event per document read (a GET, and each hit a search returns) from an index named in `read_watched_fields`, carrying the watched field names in the returned source (or their values when `read_metadata_only` is false).
- `COMPLIANCE_DOC_WRITE`: one event per document indexed, updated or deleted in an index matching `write_watched_indices`, with the id, version and operation. It can also carry the source, or a JSON diff against the previous version (`write_log_diffs`).
- `COMPLIANCE_INTERNAL_CONFIG_READ` and `_WRITE`: reads and writes of the security configuration.
- `COMPLIANCE_EXTERNAL_CONFIG`: once at node start, the node's settings.

[ADR 0171](0171-audit-parity-stored-config-and-bounded-sinks.md) stores and shows the `compliance` keys but raises none of these.

The constraints are:

- S3 requests scale with nodes and bytes, never with documents.
- An idle node makes none.
- The request path never waits on a sink.
- Memory is bounded.
- Knobs are persisted settings.

## Decision

Two reviewers agreed on every point. A third broke their tie on where the read hook sits.

- **The stored audit document is the switch.**
  - No new cluster setting. Events are raised only when the stored document's `enabled` is true, `compliance.enabled` is true, the category is not in `disabled_categories`, and the user is not in `read_ignore_users` or `write_ignore_users`.
  - A cluster with no stored audit document, or with the default one (`enabled: false`), raises nothing and pays one `Option` check a request.
  - The compliance part of the document is compiled once, when the document is loaded: patterns, lists and flags. Nothing is parsed per event.
- **Patterns and validation.**
  - `read_watched_fields` must be an object of index pattern to a list of field patterns, at most 256 entries of at most 256 bytes. The patterns take `*` and `?`.
  - Stock's `/regex/` patterns are refused with a 400, not stored to match nothing.
  - The ignore lists take the same patterns.
  - The audit indices (`security-auditlog-*`) are never watched, so the index sink cannot audit its own writes.
- **`write_log_diffs: true` together with `write_metadata_only: false` is refused with a 400.** That is the only pair under which stock writes a diff, and a diff needs the previous document: a data-dependent read per write. Every other pair is stored as stock stores it.
- **Volume is bounded by caps, so a flood of compliance events cannot crowd out other events.**
  - At most 100 compliance events are built per request. Past that, one `COMPLIANCE_EVENTS_DROPPED` line with the count stands for the rest, so a 10,000-hit page formats about 100 lines.
  - Each window holds at most 500 `COMPLIANCE_DOC_*` events, inside the existing 1000.
  - A window is bounded at 768 KiB of lines, so the webhook's 1 MiB body is never exceeded and the window is never refused whole.
  - Compliance lines may fill at most half of the log queue. Past that they are dropped and counted, which leaves room for `MISSING_PRIVILEGES` and configuration changes.
  - A field value is cut at 256 bytes, and one event at 2 KiB.
- **Internal configuration.** Each request to `/_plugins/_security/api/` raises one event after it is answered, with `internal_config` on: a 2xx `GET` raises `COMPLIANCE_INTERNAL_CONFIG_READ`, and a 2xx `PUT`, `PATCH`, `POST` or `DELETE` raises `_WRITE`.
  - The event names the stock security index `.opendistro_security` and the configuration type as the document id.
  - A response hook in the REST router sees every such route once, so a new management route cannot be missed.
  - The node's own refreshes of its security snapshot raise nothing.
  - `AUDIT_CONFIG_CHANGED` stays unconditional, as ADR 0171 says.
- **External configuration.** The node raises one `COMPLIANCE_EXTERNAL_CONFIG` event a process, when `external_config` is on at its first answered request. Stock logs it once at start, and switching it on later raises nothing until a restart, as in stock.
  - The event carries an allowlist: the node's name and version, and an allowlist of the persisted security settings it holds (switches and counts, never an address or a key).
  - It never carries the environment. The environment holds store credentials, and a denylist would leak the first new secret.
- **Writes are recorded per item, on the node that answers the REST request, after the write is committed.**
  - Hooks: `_bulk`, `_doc` and `_create` index, `_update`, and delete.
  - Each event takes the concrete index, id, version and operation from the item's result.
  - The source comes from the request body, cut, when `write_metadata_only` is false. For `_update` it is the merged document, as stock logs it. A `_bulk` item carries none, because bulk sources are streamed; this is documented as a difference.
  - The owner-side bulk handler is not hooked. It does not know the user, and it would see the audit sink's own bulks.
- **Reads are recorded per document, on the node that answers the REST request, by a tap on the response body** (amended; see "Amendment: the response tap" below).
  - The router's response hook gives a tap for each request when the category is on and the user is not ignored. With none, a request pays one `Option` check.
  - The tap sees every body byte the handler writes, before `filter_path` cuts it, so a filter cannot hide a read.
  - A streaming scanner finds each object holding `_source` beside an `_index`, its own or the nearest enclosing object's (explain's `get._source`), at any depth: search, scroll, msearch, top_hits, inner_hits, GET, mget and explain alike. It never looks for documents inside a `_source`.
  - The `_source` of an unwatched index is skipped unparsed. In a watched one each leaf's dotted path is matched against the watched fields, and an event is raised only when one is present, as stock does.
  - Document writes (`_bulk`, `_update`, `_create`, and `_doc` with `PUT`, `POST` or `DELETE`) are not tapped, so a write's answer is never also a read.
  - Past the per-request cap, events are counted without being formatted.
  - The security `ReadView` is not used. It is `None` for an unrestricted caller, so a hook on it would never record administrators. The reader crate is untouched.

## Costs

- **S3:** no new request.
  - Compliance events reach the object store only through ADR 0171's sink: one bulk a node a window, at most 1000 documents and 768 KiB, and nothing while idle.
  - At 300 nodes all raising events, that is 300 small bulks a minute against the day's audit index, the same bound as today.
  - The audit index is one a cluster a day, never one a tenant.
- **CPU:**
  - A request with no plan pays one check.
  - A request from an audited user pays one linear pass of the scanner over its JSON response, with no allocation past a few fixed buffers (64 frames, names of 256 bytes, paths of 1 KiB, 3 KiB of fields a document). Not measured yet; a later change may skip the tap when no target of the request can match a watched pattern.
  - A hit on an unwatched index pays one pattern match against the compiled list, and its source is skipped by bracket counting.
  - A watched hit pays a field match per leaf of its returned source and one line's formatting, the formatting bounded by the per-request cap.
- **Memory:** a line is at most 2 KiB. Queues are bounded as before, and compliance takes at most half of the log queue.

## Where the reviews differed

- **Read hook placement.**
  - Reviewer B would carry the watched fields in `ReadView` into the reader's source filter, which already walks each hit.
  - Reviewer A would build a separate per-request plan and raise the events at the node's render seam.
  - The tie-break chose A, for three reasons:
    - `ReadView` is `None` for unrestricted callers.
    - Making it `Some` would change every route that branches on it.
    - A flat per-request list cannot express index-pattern-to-field rules over wildcard and alias reads.
- **`write_log_diffs`.** B would refuse it whenever it is true. A would refuse only the pair stock diffs under. A's rule was kept, because stock configurations with the harmless pair stay loadable.

## Amendment: the response tap

The render seams were dropped before they were built. Building them found about ten render paths (search, scroll, msearch, top_hits, inner_hits, collapse, GET, mget, explain, termvectors) plus rank_eval, each a place a new route could miss. Two new independent reviews were asked to choose between those seams, a reader-side hook, and a tap on the response body. Both chose the tap:

- One seam sees every route that returns documents, including routes added later, and no reader or coordinator code changes.
- The tap must sit before `filter_path`, on the raw bytes the handler writes, and tap every route by default except a fixed list of document writes.
- The scanner must be structural and streaming, with bounded memory, and must not look for documents inside a `_source`, so a stored document cannot forge an event.
- Both asked for the differences to be written down: SQL rows, `fields` and `docvalue_fields`, termvectors, and a `GET _source` body (no envelope) are not seen; a response that fails mid-stream still records the documents already sent; non-JSON formats (YAML, CBOR, SMILE) are not seen.
- One reviewer asked for a check that classifies every route as read or write. A unit-level pin of the write list stands in for it; the check is a follow-up.

