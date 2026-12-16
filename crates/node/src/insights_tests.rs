use super::*;

/// A read that no age cuts off.
const NOW: u64 = 20_000;
const LIM: Limits = Limits {
    window_millis: 1_000_000_000,
    windows: 100,
    top_n: 1,
    tenants: 1,
};

fn limits(top_n: usize, windows: usize, tenants: usize) -> Limits {
    Limits {
        window_millis: 1_000,
        windows,
        top_n,
        tenants,
    }
}

fn offer(i: &Insights, now: u64, l: &Limits, tenant: &str, took: u64, io: u64, bytes: u64) -> bool {
    let mut built = false;
    let probe = Probe {
        values: [took, io, bytes],
        tenant,
    };
    i.offer(now, l, &probe, || {
        built = true;
        Record {
            took_nanos: took,
            store_nanos: io,
            bytes,
            tenant: tenant.to_owned(),
            opaque_id: format!("job-{}", took % 2),
            ..Record::default()
        }
    });
    built
}

#[test]
fn a_window_keeps_the_worst_n_of_each_metric_and_builds_no_other() {
    let i = Insights::new();
    let l = limits(3, 2, 0);
    for took in [5, 1, 9, 7, 3] {
        offer(&i, 10, &l, "", took, took, took);
    }
    let top = i.top(NOW, &LIM, Metric::Latency, &Filter::default(), 10);
    let got: Vec<u64> = top.iter().map(|r| r.took_nanos).collect();
    assert_eq!(got, [9, 7, 5]);
    assert!(
        !offer(&i, 10, &l, "", 2, 2, 2),
        "a worse search is not built"
    );
    assert!(offer(&i, 10, &l, "", 8, 8, 8));
    // A search that is slow on io only still makes the io list.
    assert!(offer(&i, 10, &l, "", 0, 50, 0));
    let io = i.top(NOW, &LIM, Metric::Io, &Filter::default(), 1);
    assert_eq!(io[0].store_nanos, 50);
}

#[test]
fn a_window_past_its_time_is_closed_and_the_oldest_closed_one_dropped() {
    let i = Insights::new();
    let l = limits(2, 2, 0);
    offer(&i, 1_000, &l, "", 10, 0, 0);
    offer(&i, 2_500, &l, "", 20, 0, 0);
    offer(&i, 4_000, &l, "", 30, 0, 0);
    offer(&i, 5_500, &l, "", 40, 0, 0);
    let got: Vec<u64> = i
        .top(NOW, &LIM, Metric::Latency, &Filter::default(), 10)
        .iter()
        .map(|r| r.took_nanos)
        .collect();
    assert_eq!(got, [40, 30, 20], "the window of 10 is dropped, three kept");
    let none = limits(2, 0, 0);
    offer(&i, 9_000, &none, "", 50, 0, 0);
    offer(&i, 11_000, &none, "", 60, 0, 0);
    let got: Vec<u64> = i
        .top(NOW, &LIM, Metric::Latency, &Filter::default(), 10)
        .iter()
        .map(|r| r.took_nanos)
        .collect();
    assert_eq!(got, [60], "no closed window is kept at 0");
}

#[test]
fn a_tenants_worst_survive_slower_searches_of_others_and_filters_narrow() {
    let i = Insights::new();
    let l = limits(1, 1, 10);
    offer(&i, 10, &l, "small", 5, 0, 0);
    offer(&i, 10, &l, "small", 4, 0, 0);
    offer(&i, 10, &l, "big", 900, 0, 0);
    let only = Filter {
        tenant: Some("small"),
        ..Filter::default()
    };
    let got: Vec<u64> = i
        .top(NOW, &LIM, Metric::Latency, &only, 10)
        .iter()
        .map(|r| r.took_nanos)
        .collect();
    assert_eq!(got, [5, 4]);
    let opaque = Filter {
        opaque_id: Some("job-0"),
        ..Filter::default()
    };
    assert!(
        i.top(NOW, &LIM, Metric::Latency, &opaque, 10)
            .iter()
            .all(|r| r.opaque_id == "job-0")
    );
    let neither = Filter {
        tenant: Some("small"),
        opaque_id: Some("nobody"),
        trace_id: None,
    };
    assert!(i.top(NOW, &LIM, Metric::Latency, &neither, 10).is_empty());
}

#[test]
fn only_the_tracked_tenants_with_the_worst_searches_have_a_list() {
    let i = Insights::new();
    let l = limits(1, 1, 2);
    offer(&i, 10, &l, "a", 100, 0, 0);
    offer(&i, 10, &l, "b", 50, 0, 0);
    assert!(
        !offer(&i, 10, &l, "c", 10, 0, 0),
        "weaker than both tracked"
    );
    assert!(offer(&i, 10, &l, "d", 70, 0, 0), "displaces the weakest, b");
    let tenants: Vec<String> = i
        .top(NOW, &LIM, Metric::Latency, &Filter::default(), 10)
        .iter()
        .map(|r| r.tenant.clone())
        .collect();
    assert_eq!(tenants, ["a", "d"]);
    let off = limits(1, 1, 0);
    assert!(!offer(&i, 10, &off, "z", 1, 0, 0), "none tracked at 0");
}

#[test]
fn a_window_older_than_the_settings_keep_is_not_served_and_a_zero_is_never_kept() {
    let i = Insights::new();
    let l = limits(3, 1, 0);
    offer(&i, 1_000, &l, "", 10, 10, 10);
    let fresh = i.top(1_500, &l, Metric::Latency, &Filter::default(), 10);
    assert_eq!(fresh.len(), 1);
    let stale = i.top(3_000, &l, Metric::Latency, &Filter::default(), 10);
    assert!(stale.is_empty(), "two windows on, none is served");
    assert!(
        !offer(&i, 1_500, &l, "", 0, 0, 0),
        "no store time or bytes is no reason to keep a record"
    );
}

#[test]
fn a_tenant_limit_lowered_since_is_met_by_the_next_insert() {
    let i = Insights::new();
    offer(&i, 10, &limits(1, 1, 4), "a", 40, 0, 0);
    offer(&i, 10, &limits(1, 1, 4), "b", 30, 0, 0);
    offer(&i, 10, &limits(1, 1, 4), "c", 20, 0, 0);
    let one = limits(1, 1, 1);
    offer(&i, 10, &one, "d", 50, 0, 0);
    let tenants: Vec<String> = i
        .top(NOW, &LIM, Metric::Latency, &Filter::default(), 10)
        .iter()
        .map(|r| r.tenant.clone())
        .collect();
    assert!(tenants.contains(&"d".to_owned()), "{tenants:?}");
    assert!(!tenants.contains(&"c".to_owned()), "{tenants:?}");
}

#[test]
fn a_body_is_noted_up_to_its_cap_by_characters_and_ends_with_its_guard() {
    {
        let _note = arm_body();
        note_body("é".repeat(1_500).as_bytes());
        note_body(&[0xff; 4_000]);
        let text = take_body();
        assert!(text.len() <= BODY_CAP, "{}", text.len());
        assert!(text.starts_with("éé"));
    }
    note_body(b"after the guard");
    assert!(take_body().is_empty(), "a thread not armed notes nothing");
}

// docs/specs/query-insights-cluster AC-3: the filter is applied before the cut.
#[test]
fn a_filter_is_applied_before_the_answer_is_cut_to_size() {
    let i = Insights::new();
    let l = limits(10, 1, 10);
    for took in [900, 800, 700] {
        offer(&i, 10, &l, "loud", took, took, took);
    }
    offer(&i, 10, &l, "quiet", 5, 5, 5);
    let only = Filter {
        tenant: Some("quiet"),
        ..Filter::default()
    };
    let one = i.top(NOW, &LIM, Metric::Latency, &only, 1);
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].tenant, "quiet");
    let loudest = i.top(NOW, &LIM, Metric::Latency, &Filter::default(), 1);
    assert_eq!(loudest[0].tenant, "loud");
}

#[test]
#[ignore = "a measurement"]
fn recording_cost() {
    let i = Insights::new();
    let l = limits(10, 5, 1_000);
    let n = 2_000_000u64;
    let start = std::time::Instant::now();
    for k in 0..n {
        let took = k.wrapping_mul(2_654_435_761) % 1_000_000;
        let tenant = format!("t{}", k % 5_000);
        let probe = Probe {
            values: [took, took / 2, took * 3],
            tenant: &tenant,
        };
        i.offer(k / 100, &l, &probe, || Record {
            took_nanos: took,
            store_nanos: took / 2,
            bytes: took * 3,
            tenant: tenant.clone(),
            ..Record::default()
        });
    }
    let each = start.elapsed().as_nanos() / u128::from(n);
    println!("record offer: {each} ns each (includes building the tenant name)");
}
