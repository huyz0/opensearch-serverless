# Verified: alerting-comments

- AC-1: `the_stock_comment_recording_replays_without_a_difference` in crates/node/tests/server/alerting_comments_stock.rs (steps 4 to 8).
- AC-2: `the_stock_comment_recording_replays_without_a_difference` in crates/node/tests/server/alerting_comments_stock.rs (steps 14 to 16).
- AC-3: `the_stock_comment_recording_replays_without_a_difference` in crates/node/tests/server/alerting_comments_stock.rs (steps 17 to 20).
- AC-4: `the_stock_comment_recording_replays_without_a_difference` in crates/node/tests/server/alerting_comments_stock.rs (steps 9 to 13, 21); `a_search_naming_more_than_a_thousand_alerts_is_refused` in crates/node/tests/server/alerting_comments_stock.rs; `a_search_pins_only_a_lone_entity_id_term_or_terms` and `equal_keys_list_later_made_first_when_descending` in crates/node/src/alerting_route/comments/tests.rs.
- AC-5: `a_comment_survives_an_acknowledge_of_its_alert` in crates/node/tests/server/alerting_comments_stock.rs.
- AC-6: `a_set_holds_at_most_two_hundred_comments_of_four_kib` in crates/node/tests/server/alerting_comments_stock.rs; `comment_bytes_stop_at_their_budget_and_leave_the_alerts_writable` in the same file; `the_comment_budget_leaves_the_alerts_room_in_the_set` in crates/node/src/alerting_route/comments/tests.rs.
- AC-7: `the_stock_comment_recording_replays_without_a_difference`, no gaps.
