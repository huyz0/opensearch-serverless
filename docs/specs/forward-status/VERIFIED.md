# Verified: a forwarded write keeps its owner's 503

Tests run in the cloud sandbox.

- AC-1: `only_a_503_is_marked_unavailable_on_the_wire` in crates/node/src/bulk_handler.rs and `an_owners_unavailable_answer_stays_a_503_through_the_forward` in crates/node/src/cluster_owner/wire.rs.
- AC-2: `a_mark_of_this_nodes_own_onward_forward_is_not_passed_back` in crates/node/src/bulk_handler.rs.
- AC-3: `a_document_that_ends_with_the_mark_does_not_turn_a_400_into_a_503` in crates/node/src/bulk_handler.rs.
