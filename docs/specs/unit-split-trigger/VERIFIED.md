# Verified: unit split trigger

- AC-1: `a_unit_past_its_size_splits_on_its_own_and_an_index_under_its_own_size_does_not` in crates/node/tests/unit_split/trigger.rs: one node, `serverless.split.max_unit_bytes` 4096, bulks running throughout and refreshes, no call to the endpoint; unit 0 retires, no bulk is refused, and every acknowledged id is found once in the live unit its routing names. It fails when the publish does not offer the unit (unit 0 never retires). The three node tests and the five mover tests passed three runs in a row.
- AC-2: `with_splits_off_a_unit_past_its_size_stays_whole` in the same file: the size at its floor, four bulks and refreshes, the switch unset: one live unit, nothing pending.
- AC-3: `a_unit_past_its_size_splits_on_its_own_and_an_index_under_its_own_size_does_not` in crates/node/tests/unit_split/trigger.rs: its second index, created with `index.serverless.split.max_unit_bytes` of 1 GiB, is written and refreshed four times while splits are on and none runs; the test asserts its published bytes are past the cluster's 4096, and it keeps one unit. It fails when the writer does not read the index's value (it splits into two).
- AC-4: `a_split_holding_writes_past_its_deadline_gives_way_and_loses_no_write` in crates/node/tests/unit_split/mover.rs: `serverless.split.hold_millis` 1, writes running; the endpoint answers 409 naming the deadline, unit 0 stays live with nothing pending, every acknowledged id is found once. It fails without the deadline check (the split answers 200).
- AC-5: `a_split_size_is_a_whole_number_of_bytes_from_a_kibibyte` in crates/node/src/create_settings.rs, and `the_switch_reads_the_register_and_an_unset_value_is_its_default` in crates/node/src/writer/split/trigger.rs.
- AC-6: `a_unit_under_one_routing_value_is_not_split_and_its_try_is_not_repeated` in crates/node/tests/unit_split/trigger.rs: every document under one routing value, the size 4096; ten rounds with splits off read 27 to 28 requests, ten with them on read at least two more (the try's restore), ten more read at most one more than with splits off, and the next unit id stays 1 with one live unit. It fails without the guard (57 reads against 28: the full half splits again) and without the back-off (31 against 27: tried again); it passed four runs in a row. `a_split_its_caller_declines_writes_nothing_and_was_told_each_half_s_documents` in crates/writer/tests/it/split_build/limits.rs: a declined build makes no PUT, and is told the counts the built halves hold; it fails when the build does not ask.
- AC-7: `a_split_that_keeps_failing_is_not_tried_again_on_each_publish` in the same file: a 1 ms hold deadline fails every try; after the first, twenty more writes and refreshes leave the next unit id at 3. It fails without the back-off (tried again).
- Default: `writes_through_a_split_against_writes_with_none` in crates/node/tests/unit_split/evidence.rs, run once with three runs each (provisional, emulator):

```
split=false run=0 bulks=264 p50=152.5ms p99=186.0ms max=190.2ms gets=60 puts=179
split=false run=1 bulks=264 p50=153.7ms p99=174.6ms max=176.1ms gets=60 puts=180
split=false run=2 bulks=264 p50=153.8ms p99=185.1ms max=186.4ms gets=60 puts=180
split=true run=0 bulks=317 p50=152.8ms p99=191.0ms max=1751.6ms gets=229 puts=250
split=true run=1 bulks=296 p50=154.7ms p99=360.2ms max=1749.0ms gets=236 puts=245
split=true run=2 bulks=294 p50=154.4ms p99=360.2ms max=1746.9ms gets=234 puts=243
```

- The manual split with a half left empty: `a_split_asked_for_is_made_even_when_a_half_is_left_empty` in crates/node/tests/unit_split/mover.rs.
