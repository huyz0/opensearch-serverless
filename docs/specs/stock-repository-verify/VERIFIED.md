# Verified: a member answers snapshot repository verification

- AC-1: `a_member_reading_the_managers_test_file_verifies_it`, `a_member_set_up_to_read_the_repository_fails_what_it_cannot_read` (`cargo test -p oss-node --all-features --lib -- repo_verify`: 6 passed), seen red with the base path prefix left empty.
- AC-2: `a_repository_the_member_does_not_read_is_not_checked`, `a_read_only_repository_is_read_without_a_test_file`, seen red with the roots check disabled and with a missing `index.latest` failing; `an_fs_base_path_is_a_prefix_under_the_location` (`cargo test -p oss-blob --test source_roots`).
- AC-3: `the_handler_answers_empty_or_javas_repository_exceptions`.
- AC-4: `a_repository_exception_keeps_its_repository_both_ways` (`cargo test -p oss-transport --test wire -- exceptions`), reading the rows Java 3.10 wrote in `fixtures/transport/exception-fields.txt`; seen red with the field written as absent.
- AC-5: `a_store_that_never_answers_fails_at_the_deadline` (a FIFO as `master.dat`, 200 ms deadline; a repository outside the roots still answered while four reads hang; the count back to 0 once the FIFO closes).
- AC-7: `an_fs_repository_is_read_under_its_base_path` (`cargo test -p oss-node --all-features --lib -- stock_s3`), `an_fs_base_path_is_a_prefix_under_the_location`.
- AC-6: `docs/specs/stock-repository-verify/rig_verify.py` PASS (2026-12-27, again after the review fixes on 2026-12-28; rig of 3 Java nodes and member rust-1): inside, outside and read-only registrations verified on rust-1, stock-0, stock-1 and stock-2; the member logged the outside repository as not verified here. `docs/specs/stock-switch/rig_snapshot.py` PASS without `?verify=false` (2026-12-27).
