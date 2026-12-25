//! Where the time of a search goes, read from the node's own always-on
//! breakdown on `/_prometheus/metrics`: coordination before the fan-out, the
//! wait for the shards, the reduce, and inside the shards the thread time in
//! store calls, opening and rechecking, by the source the search was served
//! from. Evidence run by hand with `--ignored --nocapture`, on the emulator
//! with the Java shell's latency: a time is not
//! a predicate, so the assertions are only that every search answered 200 and
//! that the breakdown counted what the run did.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

#[path = "suite_rig/mod.rs"]
mod suite_rig;

// ARITH: test arithmetic on counts and durations; an overflow panics the test.
#[allow(
    clippy::arithmetic_side_effects,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::disallowed_methods
)]
mod run {
    use super::suite_rig::{Cluster, wait_for};

    use oss_blob::S3Op;

    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const MAPPING: &str = r#"{"mappings":{"properties":{"body":{"type":"text"}}}}"#;

    fn fill(c: &Cluster, index: &str, docs: usize) {
        assert_eq!(
            c.call(0, "PUT", &format!("/{index}"), Some(MAPPING)).status,
            200
        );
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for chunk in 0..docs.div_ceil(5_000) {
            let mut body = String::new();
            for i in chunk * 5_000..((chunk + 1) * 5_000).min(docs) {
                body.push_str(&format!("{{\"index\":{{\"_id\":\"{i}\"}}}}\n"));
                let words: Vec<String> = (0..30).map(|_| format!("w{}", next() % 5_000)).collect();
                let noise: String = (0..8).map(|_| format!("{:016x}", next())).collect();
                body.push_str(&format!("{{\"body\":\"{} {noise}\"}}\n", words.join(" ")));
            }
            let r = c.call(0, "POST", &format!("/{index}/_bulk"), Some(&body));
            assert_eq!(r.status, 200, "{}", &r.text()[..r.text().len().min(300)]);
        }
    }

    fn scrape(c: &Cluster, slot: usize) -> HashMap<String, f64> {
        let r = c.call(slot, "GET", "/_prometheus/metrics", None);
        assert_eq!(r.status, 200);
        r.text()
            .lines()
            .filter(|l| l.starts_with("oss_request_"))
            .filter_map(|l| l.rsplit_once(' '))
            .map(|(k, v)| (k.to_owned(), v.parse().unwrap_or(0.0)))
            .collect()
    }

    /// The searches the breakdown counted, over every source.
    fn searches(m: &HashMap<String, f64>) -> f64 {
        m.iter()
            .filter(|(k, _)| k.starts_with("oss_request_source_total{kind=\"search\""))
            .map(|(_, v)| v)
            .sum()
    }

    /// A scrape once the breakdown counted `n` searches. A search is
    /// counted after its answer is sent, so a scrape right after it can
    /// miss it; two equal scrapes in a row show no count is mid-way.
    fn scrape_counted(c: &Cluster, slot: usize, n: f64) -> HashMap<String, f64> {
        let mut last = scrape(c, slot);
        wait_for("the breakdown counted every search", 30, || {
            let now = scrape(c, slot);
            let settled = searches(&now) == n && now == last;
            last = now;
            settled
        });
        last
    }

    fn search(c: &Cluster, slot: usize, index: &str, i: usize) {
        let q = format!(
            r#"{{"size":10,"query":{{"match":{{"body":"w{} w{}"}}}}}}"#,
            i * 37 % 5_000,
            i * 101 % 5_000
        );
        let r = c.call(slot, "POST", &format!("/{index}/_search"), Some(&q));
        assert_eq!(r.status, 200, "{}", &r.text()[..r.text().len().min(300)]);
    }

    /// What the searches between two scrapes did, per search and source.
    fn report(label: &str, before: &HashMap<String, f64>, after: &HashMap<String, f64>) {
        let d =
            |k: &str| after.get(k).copied().unwrap_or(0.0) - before.get(k).copied().unwrap_or(0.0);
        println!("== {label}");
        for source in ["memory", "store", "cold_open"] {
            let n = d(&format!(
                "oss_request_source_total{{kind=\"search\",source=\"{source}\"}}"
            ));
            if n < 1.0 {
                continue;
            }
            let phase = |p: &str| {
                d(&format!(
                    "oss_request_phase_seconds_sum{{kind=\"search\",source=\"{source}\",phase=\"{p}\"}}"
                )) / n
                    * 1000.0
            };
            let part = |p: &str| {
                d(&format!(
                    "oss_request_part_seconds_total{{kind=\"search\",source=\"{source}\",part=\"{p}\"}}"
                )) / n
                    * 1000.0
            };
            let calls = |p: &str| {
                d(&format!(
                    "oss_request_part_calls_total{{kind=\"search\",source=\"{source}\",part=\"{p}\"}}"
                )) / n
            };
            let reads = |w: &str| {
                d(&format!(
                    "oss_request_store_reads_total{{kind=\"search\",source=\"{source}\",what=\"{w}\"}}"
                )) / n
            };
            println!(
                "  {source:9} n={n:5.0}  wall ms: coordinate {:7.3} shard_wait {:7.3} reduce {:7.3}",
                phase("coordinate"),
                phase("shard_wait"),
                phase("reduce")
            );
            println!(
                "            of coordinate, waiting on the store: {:7.3} ms",
                d(&format!(
                    "oss_request_coordinate_store_seconds_total{{kind=\"search\",source=\"{source}\"}}"
                )) / n
                    * 1000.0
            );
            println!(
                "            thread ms: shard {:7.3} store {:7.3} open {:7.3} recheck {:7.3}  (recheck calls {:.3}/search)",
                part("shard"),
                part("store"),
                part("open"),
                part("recheck"),
                calls("recheck")
            );
            println!(
                "            store reads {:6.2}/search, {:9.0} bytes/search",
                reads("requests"),
                reads("bytes")
            );
        }
    }

    fn built(docs: usize, indices: &[(&str, usize)]) -> Cluster {
        let mut c = Cluster::new(30_000, 1, false).expect("a store");
        c.set("OSS_ROLES", "ingest");
        let _ = c.add("w");
        fill(&c, "main", docs);
        for (name, n) in indices {
            fill(&c, name, *n);
        }
        c.retire(0);
        c.set("OSS_ROLES", "search");
        c
    }

    /// A fresh search node: its first search opens the shard, the next ones
    /// find it held; with a small page cache they read the store.
    fn warm_and_cold(c: &mut Cluster, label: &str, cache: &str, recheck: &str) {
        c.put_setting("serverless.search.read_block_recheck_millis", recheck);
        c.set("OSS_PAGE_CACHE_BYTES", cache);
        let slot = c.add(label);
        wait_for("node answers", 60, || {
            c.call(slot, "GET", "/_prometheus/metrics", None).status == 200
        });
        let t0 = scrape(c, slot);
        search(c, slot, "main", 1);
        let t1 = scrape(c, slot);
        report(&format!("{label}: first search (cold open)"), &t0, &t1);
        for i in 2..302 {
            search(c, slot, "main", i);
        }
        let t2 = scrape(c, slot);
        report(
            &format!("{label}: 300 more searches, cache {cache} B, recheck {recheck} ms"),
            &t1,
            &t2,
        );
    }

    /// The breakdown counts what a booted node did: the first search opens
    /// the shard, so it is a cold open that waited on the store before its
    /// fan-out; the next ones are served from memory, with no store wait.
    /// A warm search that finds the freshness verdict on the released
    /// shard's head older than its keep (2 s, `tail_fresh`) reads the head
    /// again: on a slow host one of the ten can, and it is counted as
    /// served from the store, one head GET and nothing else.
    #[test]
    fn a_cold_then_a_warm_search_are_told_apart() {
        let mut c = built(300, &[]);
        let slot = c.add("s");
        wait_for("node answers", 60, || {
            c.call(slot, "GET", "/_prometheus/metrics", None).status == 200
        });
        let t0 = scrape(&c, slot);
        let before = searches(&t0);
        search(&c, slot, "main", 1);
        let t1 = scrape_counted(&c, slot, before + 1.0);
        // GETs of the shard's head, `shards/<hex>-main#0`.
        let heads = || {
            c.reads_by_key()
                .into_iter()
                .filter(|(op, key, _)| {
                    *op == S3Op::Get && key.starts_with("shards/") && key.ends_with("-main#0")
                })
                .map(|(_, _, n)| n)
                .sum::<u64>()
        };
        let heads_before = heads();
        let warm = std::time::Instant::now();
        for i in 2..12 {
            search(&c, slot, "main", i);
        }
        let warm_ms = warm.elapsed().as_millis() as f64;
        let t2 = scrape_counted(&c, slot, before + 11.0);
        let heads_read = (heads() - heads_before) as f64;
        let d = |a: &HashMap<String, f64>, b: &HashMap<String, f64>, k: &str| {
            b.get(k).copied().unwrap_or(0.0) - a.get(k).copied().unwrap_or(0.0)
        };
        let source =
            |s: &str| format!("oss_request_source_total{{kind=\"search\",source=\"{s}\"}}");
        assert_eq!(d(&t0, &t1, &source("cold_open")), 1.0);
        let from_store = d(&t1, &t2, &source("store"));
        assert_eq!(
            from_store, heads_read,
            "a warm search read the store for more than a head"
        );
        // The head is read again at most once a keep (250 ms for the owner
        // read, the shorter of the two): a verdict not kept fails this.
        assert!(
            from_store <= (warm_ms / 250.0).floor() + 1.0,
            "{from_store} head reads in {warm_ms} ms of warm searches"
        );
        assert_eq!(d(&t1, &t2, &source("memory")), 10.0 - from_store);
        assert_eq!(d(&t1, &t2, &source("cold_open")), 0.0);
        let reads = |s: &str| {
            format!(
                "oss_request_store_reads_total{{kind=\"search\",source=\"{s}\",what=\"requests\"}}"
            )
        };
        assert_eq!(d(&t1, &t2, &reads("store")), from_store);
        let store = |s: &str| {
            format!("oss_request_coordinate_store_seconds_total{{kind=\"search\",source=\"{s}\"}}")
        };
        assert!(d(&t0, &t1, &store("cold_open")) > 0.0);
        assert_eq!(d(&t1, &t2, &store("memory")), 0.0);
        let fanned = |s: &str| {
            format!(
                "oss_request_phase_seconds_count{{kind=\"search\",source=\"{s}\",phase=\"shard_wait\"}}"
            )
        };
        assert_eq!(d(&t1, &t2, &fanned("memory")), 10.0 - from_store);
        assert_eq!(d(&t1, &t2, &fanned("store")), from_store);
    }

    /// `profile: true` answers where this search's time went, over one shard
    /// and over several, cold and then warm, and adds nothing when it is
    /// not asked for.
    #[test]
    fn a_profiled_search_says_where_its_time_went() {
        let mut c = Cluster::new(30_000, 100, false).expect("a store");
        c.set("OSS_ROLES", "ingest");
        let _ = c.add("w");
        fill(&c, "main", 300);
        let one = r#"{"settings":{"number_of_shards":1},"mappings":{"properties":{"body":{"type":"text"}}}}"#;
        assert_eq!(c.call(0, "PUT", "/one", Some(one)).status, 200);
        let bulk = "{\"index\":{\"_id\":\"1\"}}\n{\"body\":\"w1 w2\"}\n";
        assert_eq!(c.call(0, "POST", "/one/_bulk", Some(bulk)).status, 200);
        c.retire(0);
        c.set("OSS_ROLES", "search");
        let slot = c.add("s");
        for index in ["main", "one"] {
            let ask = |profile: &str| {
                let q = format!(r#"{{"profile":{profile},"query":{{"match_all":{{}}}}}}"#);
                let r = c.call(slot, "POST", &format!("/{index}/_search"), Some(&q));
                assert_eq!(r.status, 200, "{}", r.text());
                serde_json::from_str::<serde_json::Value>(&r.text()).expect("json")
            };
            let cold = ask("true");
            let p = &cold["profile"];
            assert_eq!(p["shards"], serde_json::json!([]), "{index}");
            let s = &p["serverless"];
            if index == "main" {
                assert_eq!(s["source"], "cold_open", "{index}: {cold}");
                assert!(
                    s["store"]["get"].as_u64().unwrap() + s["store"]["get_range"].as_u64().unwrap()
                        > 0
                );
                assert!(s["store"]["bytes_read"].as_u64().unwrap() > 0);
                assert!(s["open"]["count"].as_u64().unwrap() >= 1);
            }
            assert!(s["took_in_nanos"].as_u64().unwrap() > 0);
            assert!(
                s["shard_wait_in_nanos"].as_u64().unwrap() > 0,
                "{index}: {cold}"
            );
            assert!(cold["hits"]["total"]["value"].as_u64().unwrap() > 0);
            let warm = ask("true");
            let w = &warm["profile"]["serverless"];
            assert_eq!(w["source"], "memory", "{index}: {warm}");
            assert_eq!(w["store"]["get"], 0);
            assert_eq!(w["store"]["bytes_read"], 0);
            assert_eq!(w["open"]["count"], 0);
            let plain = ask("false");
            assert!(plain.get("profile").is_none(), "{index}");
        }
    }

    /// Boots a search node over an index a writer built, with `enabled` for
    /// `serverless.insights.enabled`, searches once and answers the node's
    /// top queries.
    fn top_after_one_search(enabled: &str) -> serde_json::Value {
        let mut c = Cluster::new(30_000, 100, false).expect("a store");
        c.set("OSS_ROLES", "ingest");
        let _ = c.add("w");
        fill(&c, "main", 300);
        c.retire(0);
        c.put_setting("serverless.insights.enabled", enabled);
        c.set("OSS_ROLES", "search");
        let slot = c.add("s");
        let q = r#"{"query":{"match_all":{}}}"#;
        let r = c.call(slot, "POST", "/main/_search", Some(q));
        assert_eq!(r.status, 200, "{}", r.text());
        let r = c.call(slot, "GET", "/_insights/top_queries", None);
        assert_eq!(r.status, 200, "{}", r.text());
        serde_json::from_str(&r.text()).expect("json")
    }

    #[test]
    fn a_cold_search_is_kept_with_its_store_reads_and_off_keeps_nothing() {
        let on = top_after_one_search("true");
        let list = on["top_queries"].as_array().expect("a list");
        assert_eq!(list.len(), 1, "{on}");
        let s = &list[0]["x_serverless"];
        assert_eq!(s["source"], "cold_open", "{on}");
        assert!(s["store"]["time_in_nanos"].as_u64().unwrap() > 0, "{on}");
        assert!(s["store"]["bytes_read"].as_u64().unwrap() > 0, "{on}");
        assert!(s["shard_wait_in_nanos"].as_u64().unwrap() > 0, "{on}");
        let off = top_after_one_search("false");
        assert_eq!(off["top_queries"], serde_json::json!([]), "{off}");
    }

    #[test]
    #[ignore = "a measurement, run by hand"]
    fn insights_overhead() {
        for enabled in ["false", "true", "false", "true"] {
            let mut c = Cluster::new(30_000, 100, false).expect("a store");
            c.set("OSS_ROLES", "ingest");
            let _ = c.add("w");
            fill(&c, "main", 300);
            c.retire(0);
            c.put_setting("serverless.insights.enabled", enabled);
            c.set("OSS_ROLES", "search");
            let slot = c.add("s");
            let q = r#"{"query":{"match_all":{}},"size":3}"#;
            for _ in 0..200 {
                assert_eq!(c.call(slot, "POST", "/main/_search", Some(q)).status, 200);
            }
            let n = 3_000u32;
            let start = std::time::Instant::now();
            for _ in 0..n {
                c.call(slot, "POST", "/main/_search", Some(q));
            }
            println!(
                "insights {enabled}: {} us a warm search",
                start.elapsed().as_micros() / u128::from(n)
            );
        }
    }

    #[test]
    #[ignore = "a measurement, run by hand"]
    fn warm_cold_and_recheck() {
        let mut c = built(20_000, &[]);
        warm_and_cold(&mut c, "big-cache", "268435456", "30000");
        warm_and_cold(&mut c, "tiny-cache", "1048576", "30000");
        // Recheck every search against never: the cost of a descriptor GET.
        warm_and_cold(&mut c, "recheck-always", "268435456", "1");
        warm_and_cold(&mut c, "recheck-never", "268435456", "0");
    }

    #[test]
    #[ignore = "a measurement, run by hand"]
    fn many_small_a_few_busy_cache_smaller_than_data() {
        let small: Vec<(String, usize)> = (0..40).map(|i| (format!("small{i}"), 300)).collect();
        let refs: Vec<(&str, usize)> = small.iter().map(|(n, d)| (n.as_str(), *d)).collect();
        let mut c = built(20_000, &refs);
        c.put_setting("serverless.search.read_block_recheck_millis", "30000");
        c.set("OSS_PAGE_CACHE_BYTES", "4194304");
        let slot = c.add("mixed");
        wait_for("node answers", 60, || {
            c.call(slot, "GET", "/_prometheus/metrics", None).status == 200
        });
        let t0 = scrape(&c, slot);
        let next = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= 1_500 {
                            return;
                        }
                        // Nine in ten go to the busy index.
                        let index = if i.is_multiple_of(10) {
                            format!("small{}", (i / 10) % 40)
                        } else {
                            "main".to_owned()
                        };
                        search(&c, slot, &index, i);
                    }
                });
            }
        });
        let t1 = scrape(&c, slot);
        report(
            "mixed: 1,500 searches, 8 clients, 40 small and 1 busy index, cache 4 MiB",
            &t0,
            &t1,
        );
    }
}
