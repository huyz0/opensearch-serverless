# Spec: chained findings between workflow delegates

Compat gap: a workflow delegate's `chained_monitor_findings` was stored and ignored, so a later delegate saw every document instead of only those an earlier delegate matched. Behaviour recorded from the stock 3.10.0 plugin in `fixtures/stock-plugins/alerting-workflow-chain.json` (recorder `alerting_workflow_chain.py`).

## Decision

A delegate may carry `chained_monitor_findings: {"monitor_id": X}`, X an earlier delegate of the same workflow. In one run, the delegate keeps, in each index X matched documents in, only the documents X matched; an index X matched nothing in is not narrowed, and a source that matched nothing narrows nothing (recorded: the later delegate then reports every new document). Only document-level delegates are narrowed; chains work through a run in order (a chained delegate's own matches feed the next), in a dry run too. The checkpoint of a narrowed delegate advances as without a chain, as the plugin's does.

The put checks the chain from the body alone (the source is a delegate that runs earlier) and reads the type of the two monitors it names, only when there is a chain: at most two monitor bodies for each chained delegate, once a put. A run adds no request: the matches are held in memory for the run. The plugin's messages are replayed (recorded steps 17 to 21).

Refused with 501 instead of serving less than the plugin: `monitor_ids` (several sources), a chained delegate that is not a document-level monitor (the plugin narrows a query-level delegate by an `ids` filter on its search; not built), and a source that is neither query-level nor document-level.

## Acceptance criteria

- AC-1: a delegate's `chained_monitor_findings` is stored and read back as `{monitor_id, monitor_ids: []}`.
- AC-2: a chain naming a monitor that is not a delegate, or one that does not run earlier, is 400 with the plugin's `Chained Findings Monitor <id> ...` validation message; a query-level source is 400 `Query level monitor can't be part of chained findings`.
- AC-3: `monitor_ids`, a chained delegate that is not document-level, and a source of another type are 501 at put.
- AC-4: a chained document-level delegate keeps, per index, the documents its source matched in the same run; an index its source matched nothing in, and a source with no matches, leave it unnarrowed.
- AC-5: the recorded puts replay with only the listed gaps.

## Gaps

- A query-level delegate chained to a document-level one is 501 at put (recorded steps 22, 24, 25, 29: the plugin narrows its search by the matched document ids).
- Several sources (`monitor_ids`) are 501.
- Not changed here and visible in the recording: the doc-level run answer is keyed by document here and by query in the plugin (`input_results.results[0]`), the plugin's `triggeredDocs` is empty for `query[tag=""]` over untagged queries, and an index empty at a monitor's first run reports none of its first documents (the shard is marked at the second run).
