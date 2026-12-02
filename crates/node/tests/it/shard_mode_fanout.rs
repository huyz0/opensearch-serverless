//! docs/specs/shard-modes AC-4: a search of an index with a shard mode
//! visits its live units only, never a retired one whose documents are
//! still published.

use oss_cluster::routing::{ShardMode, UnitLayout};

use crate::support::{Node, put_shard_copy, put_variant, request, start};

const UUID: &str = "compat-term-uuid";
const TERM: &str = r#"{"query":{"term":{"title":"brown"}}}"#;

/// An adaptive index whose unit 0 split into units 1 and 2: three slots,
/// each holding the same two matching documents, unit 0 retired.
fn split() -> Node {
    let node = start();
    let initial = UnitLayout::initial(ShardMode::Adaptive, 1).expect("initial");
    let halves = initial.plan_split(0).expect("plan");
    let layout = initial.apply(halves).expect("apply");
    assert_eq!(layout.next_unit_id(), 3);
    let mut buf = vec![0u8; 4096];
    let n = layout.to_record().write(&mut buf).expect("write");
    let json = std::str::from_utf8(&buf[..n]).expect("utf-8").to_owned();
    put_variant(&node.store, "compat-term", "moded", |j| {
        j.replace(
            r#""number_of_shards":1"#,
            &format!(r#""number_of_shards":3,"unit_layout":{json}"#),
        )
    });
    put_shard_copy(&node.store, "compat-term", UUID, 1);
    put_shard_copy(&node.store, "compat-term", UUID, 2);
    node
}

fn number_after(text: &str, key: &str) -> u64 {
    let from = text.find(key).unwrap_or_else(|| panic!("{key} in {text}")) + key.len();
    text[from..]
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .and_then(|d| d.parse().ok())
        .expect("a number")
}

#[test]
fn a_search_and_a_count_visit_the_live_units_and_never_the_retired_one() {
    let node = split();
    let r = request(
        node.addr(),
        "POST",
        "/moded/_search",
        Some(br#"{"query":{"term":{"title":"brown"}},"explain":true}"#),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let text = r.text();
    // Two documents in each of the two live units; unit 0's two are not read.
    assert_eq!(number_after(&text, r#""total":{"value":"#), 4, "{text}");
    assert_eq!(number_after(&text, r#""_shards":{"total":"#), 2, "{text}");
    assert!(!text.contains("[moded][0]"), "{text}");
    assert!(
        text.contains("[moded][1]") && text.contains("[moded][2]"),
        "{text}"
    );

    let c = request(node.addr(), "POST", "/moded/_count", Some(TERM.as_bytes()));
    assert_eq!(c.status, 200, "{}", c.text());
    assert_eq!(number_after(&c.text(), r#""count":"#), 4, "{}", c.text());
}

#[test]
fn a_routed_search_visits_the_unit_its_value_hashes_to() {
    let node = split();
    let layout = {
        let initial = UnitLayout::initial(ShardMode::Adaptive, 1).expect("initial");
        initial
            .apply(initial.plan_split(0).expect("plan"))
            .expect("apply")
    };
    for unit in [1u32, 2] {
        let value = (0..256)
            .map(|n| format!("r{n}"))
            .find(|r| layout.unit_for_routing(r).id == unit)
            .expect("a value for the unit");
        let r = request(
            node.addr(),
            "POST",
            &format!("/moded/_search?routing={value}"),
            Some(br#"{"query":{"term":{"title":"brown"}},"explain":true}"#),
        );
        assert_eq!(r.status, 200, "{}", r.text());
        let text = r.text();
        assert_eq!(number_after(&text, r#""total":{"value":"#), 2, "{text}");
        assert!(text.contains(&format!("[moded][{unit}]")), "{text}");
    }
}
