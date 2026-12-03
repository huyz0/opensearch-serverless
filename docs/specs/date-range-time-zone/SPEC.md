# date_range time_zone

## Serves

Dashboards sends a Date Range split with the browser's `time_zone`, e.g. `{"date_range":{"field":"@timestamp","ranges":[{"from":"now-1w/w","to":"now"}],"time_zone":"Europe/Paris"}}`. This node refused `time_zone` on `date_range`, so the request failed.

## Change

As `DateRangeAggregationBuilder` reads its bounds through `DocValueFormat.DateTime` with the zone, at OpenSearch 3.10.0:
- `time_zone` is a zone id (a fixed offset or an IANA region, as a `range` query reads it), or hours east of UTC as a number (`ZoneOffset.ofHours`, at most 18). Any other value is refused as not supported.
- A text bound without a zone of its own is read in the zone, whether `time_zone` comes before or after `ranges`. A number stays an instant.
- Date math (`now/d`, `||+1d`) rounds on the zone's calendar, at the request's instant.
- `from_as_string`, `to_as_string` and the generated keys are printed in the zone: the default format with the offset in force at each bound (`+01:00`, `+02:00`, or `Z` for UTC), or the `format`'s pattern at that offset.

No blob request; the zone changes only how the bounds are read and printed.

## Acceptance criteria

- AC-1: a text bound is read in the zone wherever the zone is given in the body; a region, a fixed offset and a number of hours agree; a bound with its own zone and a number keep their instant.
- AC-2: `now/d` rounds to the start of the zone's day.
- AC-3: bounds and keys are printed in the zone, with the offset in force at each, and a `format` prints in the zone too.
- AC-4: a zone this node cannot read is refused.
