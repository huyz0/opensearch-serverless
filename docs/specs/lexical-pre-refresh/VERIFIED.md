# Verification

The initial candidate started from main
`011fccdd56f93769b927f02d86fb55f2b4b2a8bd` and was rebased onto
`04ab544040197bf6eaa5acdf1474ec2f77b0247b` after #1765 and #1766 merged.
The initial evidence below was measured with the candidate tests/docs dirty; production
source was identical to that base except during the explicitly restored fault.
No production code, settings, budgets or defaults change.

- AC-1: `lexical_tail_replaces_and_deletes_existing_ids_before_refresh`
  passes through real HTTP: inserts, replacement, partial update and deletion
  expose exactly the live ids and latest phrases/sources before explicit
  refresh, and preserve them afterwards. The fixture's seed refresh can use
  a tail grant; this does not qualify masking of a published segment.
- AC-2: `overlay_off_search_waits_for_refresh_while_get_is_realtime` passes:
  a refreshed baseline stays searchable; a later insert is absent from search
  and `realtime=false` GET, present in realtime GET, and visible in lexical
  search after explicit refresh. Separately, Java
  `3.7.0-SNAPSHOT`, build `fae98a3a5f3e0af021f198cfd168df72655152eb`, was run
  locally through HTTP with `refresh_interval=-1`: unrefreshed insert,
  replacement and delete leave the old two search hits; realtime GET returns
  the replacement source; explicit refresh yields only the inserted and
  replaced ids with their new sources. This is not a stock 3.10 measurement.
- AC-3: `lexical_tail_search_requires_authentication_and_the_index_permission`
  passes: administrator phrase search sees the unrefreshed private source;
  no identity gets 401 and an authenticated user permitted only on another
  index gets 403 without that source.
- AC-4: `acknowledged_tail_survives_crash_and_owner_recovery` passes over the
  fs store and real HTTP using `Node::crash`. Cold restarted search returns
  503 with typed root cause `shard_behind_exception`; realtime GET recovers
  the acknowledged insert and replacement and confirms the deletion. Explicit
  refresh then makes only the two live ids searchable. Immediate cold restart
  read-your-writes search is not claimed.
- AC-5: `steady_pre_refresh_changes_do_not_publish_or_read_the_store` passes
  through the HTTP S3 emulator. After explicit setup publication, restoring
  everywhere visibility through REST, and warming committed ids, terms and
  source, an unrefreshed bulk insert/replacement/delete uses exactly one WAL
  PUT: 438 written bytes and no reads or other operation kinds. The searches
  needed to observe both latest documents, hide the deleted id and old terms,
  and repeat the result five times add zero of every operation kind and zero
  read/written bytes. No segment publication occurs in that measured window.
  PUT attribution uses the bounded HTTP log and refuses a truncated log; the
  emulator's per-key counters currently record only reads/HEADs. Plugin job
  loops are disabled and maintenance intervals are one hour in this cost
  fixture. These are steady foreground budgets, not deployment-idle or
  production S3 measurements.

## Commands and failures

Final focused run on the rebased candidate (`675f2388` plus the revised steady
fixture and documentation dirty), using the command below: 5 passed,
1227 filtered, 7.631 s execution after 47.63 s compilation. All five cases
ran in separate nextest processes, including the three slow cases. The two
fast baseline/budget cases also run in the normal gate. Output:
`/tmp/lexical-final-steady-focused.log`.

Historical run before the steady-cost replacement:

`cargo nextest run --locked -j 3 --all-features -p oss-node --test server
-E 'test(lexical_pre_refresh)' --run-ignored all --no-capture`: 5 passed,
1214 filtered, 5.700 s execution after 32.01 s warm compilation. Each case is a
separate nextest process; all cases were selected, including the three slow
boot cases. The two fast budget/baseline cases also run in the normal gate.
`/tmp/lexical-pre-refresh-final-focused.log` retains the output.

The first cold-build run took 25 m 12 s compilation and 7.61 s execution: 4 passed,
1 failed because PUT-prefix counts were incorrectly read from a read-only
per-key counter. The isolated diagnostic also failed at that same assertion.
The replacement uses captured HTTP methods/targets without changing the
expected WAL count or any production budget. The initial cold cost run then passed, but later diagnostics found two
additional GETs could occur in either the cold or warm observation window.
Captured requests were `packs/lexical/ledger` and the shard manifest, both
not found (zero read bytes). The existing 250 ms first-publication timer runs
before checking refresh age for a never-published shard. The cold count was
therefore a timing assumption, and is not a budget asserted by this change.
The replacement measures a published baseline and a new WAL tail, keeps the
zero-search-I/O assertion, and changes no production policy or existing budget.
Logs: `/tmp/lexical-cold-long-4.log` and `/tmp/lexical-steady-cost.log`.
Cold new-index cost and publication timing remain separately unqualified.

A temporary fault omitted acknowledged records from the tail (`push=false`).
The public REST lexical regression failed with exit 100 at its seed visibility
assertion, observing only `replace` instead of `delete,replace`. This is a real
runtime assertion failure, not a compiler error. The source was restored
byte-for-byte in a finally block. Log: `/tmp/lexical-tail-plant.log`.

Environment: Linux 6.18.64 x86-64, four allocated CPU cores, Rust 1.97.1,
nextest 0.9.152, `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0`,
`CARGO_INCREMENTAL=0`; normal repo target directory and pinned dependencies.

Full normal gate and hosted checks are required in addition to these focused
regressions; their revision-specific evidence belongs in the PR. No merge or
deployment is authorized by this document. Distributed fault/saturation,
production latency, stock 3.10 and unpublished vector search remain unqualified.
