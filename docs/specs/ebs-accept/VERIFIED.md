# Verified: accepting ebs indices

- AC-1: PARTLY MET (EA-i-a): `crates/node/tests/ebs_accept_boot.rs` (`an_ebs_index_is_created_only_while_the_switch_is_on`: 501 naming the switch while off; created with format 2 once on, a plain index keeps format 1; after turning it off a new one is 501 and the existing one is served; seen failing with the format not set); `crates/node/src/ebs_accept.rs` unit tests (seen failing with the capability ignored); `crates/format/tests/record_format.rs`. `crates/node/tests/server/index_route/ebs_create.rs` (`an_ebs_index_needs_the_quorum_log_and_every_node_serving_it`: created with format 2; refused without the quorum log, seen failing with that check removed; refused with an old lease alive). NOT-RUN: a restore into `ebs` stays 501 (EA-vii); turning the switch on with an old lease alive is not refused at the settings route, only at the create.
- AC-2: PARTLY MET (EA-i-a): `crates/format/tests/record_format.rs` (`a_format_this_build_does_not_know_is_refused_by_every_reader`, seen failing with any format accepted); `crates/format/tests/node_lease_caps.rs` (seen failing with the word unread); `crates/node/src/ebs_accept.rs` (`the_switch_and_every_live_node_must_serve_ebs`). NOT-RUN: the writer-open check (EA-i-b).
- AC-3: NOT-RUN: not built yet.
- AC-4: PARTLY MET (EA-i-a): `crates/node/tests/server/index_route/ebs_create.rs` (`an_ebs_index_never_joins_a_shared_bucket`, seen failing with the refusal removed). NOT-RUN: the `copies.min` floor and the shape-cut refusal (EA-i-b).
- AC-5: NOT-RUN: not built yet.
- AC-6: NOT-RUN: not built yet.
- AC-7: NOT-RUN: not built yet.
- AC-8: NOT-RUN: not built yet.
- AC-9: NOT-RUN: not built yet.
