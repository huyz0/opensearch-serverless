# Verified: reopening an ebs shard from this process's own quorum log

- AC-1: NOT MET (not built). The wedge it removes is measured by `crates/node/tests/ebs_outage_measure.rs` (`measure_a_store_outage_under_an_ebs_index_with_the_heartbeat_off_and_on`, ignored, run by hand): 3 of 4 runs of a 35 s outage, writes answered `NO_EBS_TAKEOVER` 503 after the store came back.
- AC-2: NOT MET, NOT-RUN: not built yet.
- AC-3: NOT MET, NOT-RUN: not built yet.
- AC-4: NOT MET, NOT-RUN: not built yet.
- AC-5: NOT MET, NOT-RUN: not built yet.
- AC-6: NOT MET, NOT-RUN: not built yet.
