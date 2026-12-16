# Point in time over an alias of one index

## Serves

Stock-compat gap: `POST /{alias}/_search/point_in_time` was 501 for every alias.

## Change

- An alias that names exactly one index (and is not a data stream) is resolved on the create path and that index is frozen; the view records the concrete index, so the stored view format is unchanged and later searches name the index.
- An alias of several indices, a data stream, a list and a pattern stay 501 (a view over several indices needs a blob format change, not built here).

## S3 request budget

One descriptor read for the alias, only after the index name failed to open as an index; an index name costs what it did.

## Acceptance criteria

- AC-1: a create over an alias of one index answers 200 and writes one view.
- AC-2: a create over an alias of two indices is 501 and writes nothing.

## Not covered

Multi-index views; data streams.
