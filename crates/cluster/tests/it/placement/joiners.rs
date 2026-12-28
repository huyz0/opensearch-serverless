//! Placing a key again over joiners alone answers what placing it over the
//! whole fleet answers, while its owner is still a member.

use oss_cluster::placement::{ShardKey, owner, owner_weighted, owner_with_added};

fn ids(prefix: &str, n: usize) -> Vec<String> {
    (0..n).map(|i| format!("{prefix}{i}")).collect()
}

#[test]
fn an_owner_placed_again_over_joiners_is_the_owner_over_the_whole_fleet() {
    let old = ids("node-", 64);
    let added = ids("joiner-", 5);
    let mut moved = 0;
    for i in 0..2_000 {
        let index = format!("ix{i}");
        let key = ShardKey::new(&index, i % 7);
        let best = owner_weighted(key, old.iter().map(String::as_str)).expect("an owner");
        assert_eq!(Some(best.0), owner(key, old.iter().map(String::as_str)));
        let again = owner_with_added(key, best, added.iter().map(String::as_str));
        let whole = owner(key, old.iter().chain(&added).map(String::as_str));
        assert_eq!(Some(again.0), whole, "{index}");
        if again.0 != best.0 {
            moved += 1;
        }
    }
    // Five joiners over 69 members take about 5/69 of the keys.
    assert!((80..220).contains(&moved), "{moved} moved");
}

#[test]
fn no_joiner_leaves_the_owner_and_its_weight() {
    let old = ids("node-", 8);
    let key = ShardKey::new("logs", 3);
    let best = owner_weighted(key, old.iter().map(String::as_str)).expect("an owner");
    assert_eq!(owner_with_added(key, best, std::iter::empty()), best);
    assert_eq!(owner_weighted(key, std::iter::empty()), None);
}
