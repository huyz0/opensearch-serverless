# Spec: chained findings between workflow delegates

Compat gap: a workflow delegate's `chained_monitor_findings` was stored and ignored, so a later delegate saw every document instead of only those an earlier delegate matched. Behaviour recorded from the stock 3.10.0 plugin in `fixtures/stock-plugins/alerting-workflow-chain.json` (recorder `alerting_workflow_chain.py`).

## Decision

A delegate may carry `chained_monitor_findings: {"monitor_id": X}`, X an earlier delegate of the same workflow. In one run, the delegate keeps, in each index X matched documents in, only the documents X matched; an index X matched nothing in is not narrowed, and a source that matched nothing narrows nothing (recorded: the later delegate then reports every new document). Only document-level delegates are narrowed; chains work through a run in order (a chained delegate's own matches feed the next), in a dry run too. The checkpoint of a narrowed delegate advances as without a chain, as the plugin's does.

The put checks the chain from the body alone (the source is a delegate that runs earlier) and reads the type of each monitor it names once, only when there is a chain: at most one monitor body for each distinct monitor named (25 delegates at most), once a put. A run of a chained workflow reads the same bodies once more before any delegate runs, so a monitor edited since the put refuses the run with nothing recorded (checkpoints and alerts untouched); a run of an unchained workflow adds no request. The matches are held in memory for the run, only for delegates that are a source (at most 10,000 ids each). The plugin's messages are replayed (recorded steps 17 to 21).

The narrowing is applied while a delegate's matches are collected, before the run's 10,000-document cut, so the cut never drops a document the source matched. The source's own set is cut like any run's (10,000, by index and id).

Refused with 501 instead of serving less than the plugin: `monitor_ids` (several sources), a chained delegate that is not a document-level monitor (the plugin narrows a query-level delegate by an `ids` filter on its search; not built), and a source that is neither query-level nor document-level.

## Acceptance criteria

- AC-1: a delegate's `chained_monitor_findings` is stored and read back as `{monitor_id, monitor_ids: []}`.
- AC-2: a chain naming a monitor that is not a delegate, or one that does not run earlier, is 400 with the plugin's `Chained Findings Monitor <id> ...` validation message; a query-level source is 400 `Query level monitor can't be part of chained findings`.
- AC-3: `monitor_ids`, a chained delegate that is not document-level, and a source of another type are 501 at put.
- AC-4: a chained document-level delegate keeps, per index, the documents its source matched in the same run; an index its source matched nothing in, and a source with no matches, leave it unnarrowed.
- AC-5: the recorded puts replay with only the listed gaps.
- AC-6: a chain runs through three delegates and in a dry run; narrowing comes before the run's cut; a monitor edited since the put (a chained delegate that is no longer document-level) refuses the run with 501 before any delegate runs.

## Gaps

- A query-level delegate chained to a document-level one is 501 at put (recorded steps 22, 24, 25, 29: the plugin narrows its search by the matched document ids).
- Several sources (`monitor_ids`, or any `monitor_ids` that is not an empty list) are 501. Narrowing a query-level search by matched ids is not recorded for several indices and the engine has no `_index` query, so it stays a refusal until it is.
- Not changed here and visible in the recording: the doc-level run answer is keyed by document here and by query in the plugin (`input_results.results[0]`), the plugin's `triggeredDocs` is empty for `query[tag=""]` over untagged queries, and an index empty at a monitor's first run reports none of its first documents (the shard is marked at the second run).
