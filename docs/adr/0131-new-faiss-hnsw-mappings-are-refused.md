# 0131: New Faiss HNSW mapping contracts require a real implementation

Status: Accepted after two independent design reviews; implementation qualification pending.

This supersedes ADR0086 for new HNSW admission only. ADR0086 retained Faiss labels while writing native Lucene graphs. Existing
indices rely on those files and labels, so an upgrade must preserve their
reads, append, merge/reopen and immutable mapping behavior. It cannot silently
convert or relabel them. The audit identifies new explicit Faiss admission as
a misleading public implementation promise.

Refuse new HNSW fields whose method selects Faiss, including its omitted-engine
method default. Keep explicitly selected Lucene HNSW and methodless baseline
acceptance. This is an explicit stock compatibility difference. Query controls,
quantized formats and model-free extended engines retain separate qualification.

Public update parsing receives the existing mapping so unchanged legacy fields
and semantic template echoes can remain accepted while new Faiss fields refuse.
Borrow mapper trees; do not flatten field prefixes. Retained legacy dynamic
vector templates may expand with their historical native graph semantics.
Existing binary-encoder materialization refusals remain in force; legacy eligibility never permits new unquantized binary-labelled fields.
Shared index/component template definitions retain deferred mapping validation.
Every concrete create, including one resolved from an old shared template,
receives no legacy exemption based on shared-template age. New/refused mixed updates must leave
register generation, mapping version and bytes unchanged.

Do not reinterpret existing model-backed native IVF as a Faiss interchange
format. Its current model API remains available; model-free IVF and disk ANN
are opt-in extended surfaces in separate decisions. No deployment, release,
Java codec change, timer or new object-store persistence path is involved.

The alternative of continuing to accept a Faiss label while documenting a
Lucene graph leaves the selected engine misleading. Swapping existing files
or changing their labels breaks compatibility. A separately explicit Lucene
mapping is already usable for new HNSW storage.

Semantic comparison reserves indexed borrowed-member arrays immediately before
comparing, not on ordinary mapping updates. Duplicate JSON keys remain parse
errors; arrays keep their order. The complete retained template prefix stays
unchanged; lower-priority non-Faiss templates may be appended. Replacing every
Faiss template with a nonempty non-Faiss list does
not need a legacy exception; adding one back is new admission. The existing
empty-list merge treats dynamic_templates:[] as omitted and does not clear
the old list; that general mapping gap remains separate. Identical/public-GET
echoes are no-ops; reordered nested template members may cause the existing
descriptor GET1/PUT1 while preserving native segment files. A lost CAS
re-evaluates against the new descriptor. Capacity refusals preserve the node's
normal429 error; no comparison or descriptor/model-reference write follows.
