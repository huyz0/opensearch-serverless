# Verified: `GET /_cat/tasks`

- AC-1: `a_listing_becomes_one_row_a_task` and `durations_print_in_their_largest_unit` in crates/node/src/by_query/tasks_route.rs; the route in `a_background_request_answers_a_task_that_finishes_with_the_synchronous_counts` in crates/node/tests/server/tasks_route.rs (seen red, 400 no handler, before the route)
