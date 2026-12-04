//! docs/specs/search-fanout-setting: the measurement a change of the default
//! width waits on. Not a gate: run with
//! `cargo test -p oss-node --features "reader writer coordinator" --test it fanout_measure -- --ignored --nocapture`.

use std::time::{Duration, Instant};

use oss_node::search::fanout_cap::FANOUT_SHARDS;

use std::sync::Arc;

use oss_blob::Emulator;
use oss_blob::{PooledStore, Rounds};

use crate::prune::{IN, QUIET, node_with};
use crate::support::loaded_sized;

/// A node whose buffer pool holds 512 buffers and queues for one, as the
/// assembled node does, so a wide search waits instead of failing.
fn node_of(
    shards: u32,
    on: bool,
    heads: impl Fn(u32) -> crate::prune::Head<'static>,
) -> crate::prune::Node {
    let store: Arc<PooledStore<Rounds<Emulator>>> = loaded_sized(
        Rounds::new(Emulator::new(64 << 20, 1)),
        512,
        Duration::from_secs(5),
    );
    node_with(shards, on, heads, store)
}

/// One cold search over `shards` shards at `width`, each blob call held
/// `delay`: wall time, requests and sequential depth.
fn cold(shards: u32, width: u32, delay: Duration) -> (Duration, u64, usize) {
    let on = node_of(shards, false, |_| QUIET);
    on.set(2, &[(FANOUT_SHARDS.key(), &width.to_string())]);
    on.store.store().reset(delay);
    let start = Instant::now();
    let (body, requests) = on.search(IN);
    let took = start.elapsed();
    assert!(
        body.contains(r#""hits""#),
        "{}",
        &body[..body.len().min(200)]
    );
    (took, requests, on.store.store().depth())
}

#[test]
#[ignore = "a measurement, not a gate"]
fn wide_cold_search_by_width() {
    let delay = Duration::from_millis(20);
    println!("blob call held {delay:?}; emulator, provisional");
    println!("shards width   wall_ms  requests  depth");
    for shards in [8u32, 32, 128] {
        for width in [1u32, 8, 16, 32, 64] {
            if width > shards.max(8) * 2 {
                continue;
            }
            let (took, requests, depth) = cold(shards, width, delay);
            println!(
                "{shards:6} {width:5} {:9.0} {requests:9} {depth:6}",
                took.as_secs_f64() * 1e3
            );
        }
    }
}

#[test]
#[ignore = "a measurement, not a gate"]
fn which_calls_by_width() {
    for width in [8u32, 32] {
        let on = node_of(32, false, |_| QUIET);
        on.set(2, &[(FANOUT_SHARDS.key(), &width.to_string())]);
        on.store.store().reset(Duration::from_millis(1));
        let (body, _) = on.search(IN);
        println!("{}", crate::prune::shards(&body));
        let mut by: std::collections::BTreeMap<String, usize> = Default::default();
        for (op, key) in on.store.store().calls() {
            let k = key.rsplit('/').next().unwrap_or("").to_string();
            *by.entry(format!("{op} {}", k.split('.').next_back().unwrap_or("")))
                .or_default() += 1;
        }
        println!("width {width}: {by:?}");
    }
}

/// `searches` concurrent cold searches over 128 shards against a pool of
/// `buffers` that queues up to 5 s: slowest wall time, shard failures.
#[test]
#[ignore = "a measurement, not a gate"]
fn concurrent_searches_by_width() {
    println!("buffers searches width  slowest_ms failed_shards");
    for buffers in [16usize, 64] {
        for width in [8u32, 16, 32] {
            for searches in [1usize, 8, 32] {
                let store: Arc<PooledStore<Rounds<Emulator>>> = loaded_sized(
                    Rounds::new(Emulator::new(64 << 20, 1)),
                    buffers,
                    Duration::from_secs(5),
                );
                let on = node_with(128, false, |_| QUIET, store);
                on.set(2, &[(FANOUT_SHARDS.key(), &width.to_string())]);
                on.store.store().reset(Duration::from_millis(20));
                let on = &on;
                let (slowest, failed) = std::thread::scope(|s| {
                    let hs: Vec<_> = (0..searches)
                        .map(|_| {
                            s.spawn(move || {
                                let t = Instant::now();
                                let r = crate::support::request(
                                    on.server.local_addr(),
                                    "POST",
                                    "/range3/_search",
                                    Some(IN.as_bytes()),
                                );
                                // 1 for a refusal or a search with a failed shard.
                                let failed = u32::from(
                                    r.status != 200 || !r.text().contains(r#""failed":0"#),
                                );
                                (t.elapsed(), failed)
                            })
                        })
                        .collect();
                    hs.into_iter()
                        .map(|h| h.join().expect("joins"))
                        .fold((Duration::ZERO, 0u32), |(a, f), (d, x)| (a.max(d), f + x))
                });
                println!(
                    "{buffers:7} {searches:8} {width:5} {:11.0} {failed:6}",
                    slowest.as_secs_f64() * 1e3
                );
            }
        }
    }
}

/// A one-shard search's latency while `wide` 128-shard searches are in
/// flight, by width and pool size: p50 and slowest of 8 narrow searches.
#[test]
#[ignore = "a measurement, not a gate"]
fn narrow_search_under_wide_load() {
    println!("buffers wide_load width  narrow_p50_ms narrow_max_ms narrow_failed");
    for buffers in [16usize, 64] {
        for width in [8u32, 16, 32] {
            for wide in [0usize, 4, 8] {
                let store: Arc<PooledStore<Rounds<Emulator>>> = loaded_sized(
                    Rounds::new(Emulator::new(64 << 20, 1)),
                    buffers,
                    Duration::from_secs(5),
                );
                crate::support::put_variant(&store, "compat-range", "narrow1", |j| j.to_owned());
                let on = node_with(128, false, |_| QUIET, store);
                on.set(2, &[(FANOUT_SHARDS.key(), &width.to_string())]);
                on.store.store().reset(Duration::from_millis(20));
                let on = &on;
                let go = |target: &'static str| {
                    let t = Instant::now();
                    let r = crate::support::request(
                        on.server.local_addr(),
                        "POST",
                        target,
                        Some(IN.as_bytes()),
                    );
                    (
                        t.elapsed(),
                        r.status == 200 && r.text().contains(r#""failed":0"#),
                    )
                };
                let mut narrow = std::thread::scope(|s| {
                    let bg: Vec<_> = (0..wide)
                        .map(|_| s.spawn(|| go("/range3/_search")))
                        .collect();
                    std::thread::sleep(Duration::from_millis(60));
                    let ns: Vec<_> = (0..8).map(|_| s.spawn(|| go("/narrow1/_search"))).collect();
                    let n: Vec<_> = ns.into_iter().map(|h| h.join().expect("joins")).collect();
                    for h in bg {
                        h.join().expect("joins");
                    }
                    n
                });
                narrow.sort_by_key(|(d, _)| *d);
                let failed = narrow.iter().filter(|(_, ok)| !ok).count();
                println!(
                    "{buffers:7} {wide:9} {width:5} {:13.0} {:13.0} {failed:6}",
                    narrow[narrow.len() / 2].0.as_secs_f64() * 1e3,
                    narrow[narrow.len() - 1].0.as_secs_f64() * 1e3
                );
            }
        }
    }
}

/// One `_msearch` of `items` identical one-shard searches, run twice (cold,
/// then warm), against the same searches sent as `items` concurrent
/// requests, the most a parallel `_msearch` could reach.
#[test]
#[ignore = "a measurement, not a gate"]
fn msearch_items_serial_and_as_concurrent_requests() {
    println!("items  msearch_cold_ms msearch_warm_ms requests_warm concurrent_cold_ms");
    for items in [1usize, 4, 16, 64] {
        let body: String = (0..items).map(|_| format!("{{}}\n{IN}\n")).collect();
        let fresh = || {
            let store: Arc<PooledStore<Rounds<Emulator>>> = loaded_sized(
                Rounds::new(Emulator::new(64 << 20, 1)),
                64,
                Duration::from_secs(5),
            );
            let on = node_with(1, false, |_| QUIET, store);
            on.store.store().reset(Duration::from_millis(20));
            on
        };
        let send = |on: &crate::prune::Node, path: &str, body: &str| {
            let t = Instant::now();
            let r = crate::support::request(
                on.server.local_addr(),
                "POST",
                path,
                Some(body.as_bytes()),
            );
            assert_eq!(r.status, 200, "{}", r.text());
            t.elapsed()
        };
        let on = fresh();
        let cold = send(&on, "/range3/_msearch", &body);
        let before = on.store.store().calls().len() as u64;
        let warm = send(&on, "/range3/_msearch", &body);
        let warm_requests = on.store.store().calls().len() as u64 - before;
        let on = fresh();
        let on = &on;
        let concurrent = std::thread::scope(|s| {
            let t = Instant::now();
            let hs: Vec<_> = (0..items)
                .map(|_| s.spawn(move || send(on, "/range3/_search", IN)))
                .collect();
            for h in hs {
                h.join().expect("joins");
            }
            t.elapsed()
        });
        println!(
            "{items:5} {:15.0} {:15.0} {warm_requests:13} {:18.0}",
            cold.as_secs_f64() * 1e3,
            warm.as_secs_f64() * 1e3,
            concurrent.as_secs_f64() * 1e3
        );
    }
}

/// One `_msearch` over `items` different one-shard indexes, all cold, and
/// the same searches sent as concurrent requests.
#[test]
#[ignore = "a measurement, not a gate"]
fn msearch_over_distinct_cold_indexes() {
    println!("items  msearch_ms  requests  concurrent_ms");
    for items in [1usize, 4, 16] {
        let fresh = || {
            let store: Arc<PooledStore<Rounds<Emulator>>> = loaded_sized(
                Rounds::new(Emulator::new(64 << 20, 1)),
                64,
                Duration::from_secs(5),
            );
            for i in 0..items {
                crate::support::put_variant(&store, "compat-range", &format!("n{i}"), |j| {
                    j.to_owned()
                });
            }
            let on = node_with(1, false, |_| QUIET, store);
            on.store.store().reset(Duration::from_millis(20));
            on
        };
        let send = |on: &crate::prune::Node, path: &str, body: &str| {
            let t = Instant::now();
            let r = crate::support::request(
                on.server.local_addr(),
                "POST",
                path,
                Some(body.as_bytes()),
            );
            assert_eq!(r.status, 200, "{}", r.text());
            assert!(
                !r.text().contains("error"),
                "{}",
                &r.text()[..r.text().len().min(300)]
            );
            t.elapsed()
        };
        let body: String = (0..items)
            .map(|i| format!("{{\"index\":\"n{i}\"}}\n{IN}\n"))
            .collect();
        let on = fresh();
        let took = send(&on, "/_msearch", &body);
        let requests = on.store.store().calls().len();
        let on = fresh();
        let on = &on;
        let concurrent = std::thread::scope(|s| {
            let t = Instant::now();
            let hs: Vec<_> = (0..items)
                .map(|i| s.spawn(move || send(on, &format!("/n{i}/_search"), IN)))
                .collect();
            for h in hs {
                h.join().expect("joins");
            }
            t.elapsed()
        });
        println!(
            "{items:5} {:11.0} {requests:9} {:13.0}",
            took.as_secs_f64() * 1e3,
            concurrent.as_secs_f64() * 1e3
        );
    }
}
