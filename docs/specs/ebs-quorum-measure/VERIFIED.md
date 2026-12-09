# Verified: quorum write log, measurements

Each planted fault named was put in, seen to fail the test named, and taken out. The measurements are ignored tests run by hand in release; [RESULTS](RESULTS.md) records each run, its command and its date.

- AC-1: `write_against_the_s3_log` in crates/writer/tests/it/quorum_log/measure/write.rs, run in full on 2026-12-09 (84 lines in RESULTS, every configuration, no failed commit). It prints per configuration, for both logs, acks/s, MB/s, p50, p99, max, S3 PUTs or peer runs a thousand acks, CPU seconds a thousand acks, the slow-peer rows and the `async` bound rows. A quorum run with an S3 request fails: red with a HEAD planted on the quorum run's store before the zero-requests check. The `async` bound is the quorum ack with peers at round trip 0 (AC-1 amended); NOT-RUN: a per-ack split of own fsync against fastest peer. CPU is read from /proc/self/stat, not getrusage. The register is in memory here: register latency is sub-slice 5b.
- AC-2: NOT-RUN: the takeover harness exists (`takeover_against_the_s3_fence` in crates/writer/tests/it/quorum_log/measure/takeover.rs; replayed records are checked equal to the logged ones, red with one record dropped from the replay; a quorum run with an S3 request fails, red with a HEAD planted). Its run at 5,000 to 40,000 records is in RESULTS as a finding: entry headers grow with the unpublished span, so the spec's sizes wait for that format fix.
- AC-3: NOT-RUN: sub-slice 5b.
- AC-4: NOT-RUN: sub-slice 5c.
- AC-5: NOT-RUN: sub-slice 5c.
- AC-6: NOT-RUN: sub-slice 5c.
